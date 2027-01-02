//! Production SQLite opening, initial migration and local owner seed.

use fs2::FileExt;
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use sqlx::migrate::Migrator;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use std::fmt;
use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::OnceCell;

static RAW_MIGRATOR: Migrator = sqlx::migrate!();
static MIGRATOR: LazyLock<Migrator> = LazyLock::new(|| {
    let migrations: Vec<sqlx::migrate::Migration> = RAW_MIGRATOR
        .iter()
        .cloned()
        .map(|mut migration| {
            // `0040_privacy_services_memory.sql` keeps its PRD-declared filename while
            // registering sequentially as schema version 6 in `_sqlx_migrations`.
            if migration.version == 40 {
                migration.version = 6;
            } else if migration.version == 41 {
                migration.version = 7;
            } else if migration.version == 42 {
                migration.version = 8;
            } else if migration.version == 43 {
                migration.version = 9;
            } else if migration.version == 44 {
                migration.version = 10;
            } else if migration.version == 45 {
                migration.version = 11;
            } else if migration.version == 46 {
                migration.version = 12;
            }
            migration
        })
        .collect();
    Migrator {
        migrations: std::borrow::Cow::Owned(migrations),
        ignore_missing: RAW_MIGRATOR.ignore_missing,
        locking: RAW_MIGRATOR.locking,
        no_tx: RAW_MIGRATOR.no_tx,
    }
});
static INSPECTION_SEQUENCE: AtomicU64 = AtomicU64::new(0);
static CANONICAL_V1: OnceCell<Vec<(String, String, String, String)>> = OnceCell::const_new();
static CANONICAL_V2_LEGACY: OnceCell<Vec<(String, String, String, String)>> = OnceCell::const_new();
static CANONICAL_V2_VERSIONED: OnceCell<Vec<(String, String, String, String)>> =
    OnceCell::const_new();
static CANONICAL_V3: OnceCell<Vec<(String, String, String, String)>> = OnceCell::const_new();
static CANONICAL_V4: OnceCell<Vec<(String, String, String, String)>> = OnceCell::const_new();
static CANONICAL_V5: OnceCell<Vec<(String, String, String, String)>> = OnceCell::const_new();
static CANONICAL_V6: OnceCell<Vec<(String, String, String, String)>> = OnceCell::const_new();
static CANONICAL_V7: OnceCell<Vec<(String, String, String, String)>> = OnceCell::const_new();
static CANONICAL_V8: OnceCell<Vec<(String, String, String, String)>> = OnceCell::const_new();
static CANONICAL_V9: OnceCell<Vec<(String, String, String, String)>> = OnceCell::const_new();
static CANONICAL_V10: OnceCell<Vec<(String, String, String, String)>> = OnceCell::const_new();
static CANONICAL_V11: OnceCell<Vec<(String, String, String, String)>> = OnceCell::const_new();
static CANONICAL_V12: OnceCell<Vec<(String, String, String, String)>> = OnceCell::const_new();
static CANONICAL_LEDGER: OnceCell<Vec<(String, String, String, String)>> = OnceCell::const_new();

/// Stable local owner identity and deterministic seed values shared by setup
/// provisioning and direct startup. The contract room snapshot pins the room
/// and owner creation timestamp so setup-before-start and no-setup startup
/// produce identical authoritative snapshots.
pub const SEED_OWNER_PRINCIPAL_ID: &str = "prn_owner_human";
pub const SEED_OWNER_DISPLAY_NAME: &str = "Demo Owner";
pub const SEED_ROOM_ID: &str = "room_night_wire";
pub const SEED_ROOM_TITLE: &str = "Night Wire";
pub const SEED_CREATED_AT: &str = "2026-01-10T09:00:00Z";

const MIGRATION_LEDGER_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS _sqlx_migrations (
    version BIGINT PRIMARY KEY,
    description TEXT NOT NULL,
    installed_on TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
    success BOOLEAN NOT NULL,
    checksum BLOB NOT NULL,
    execution_time BIGINT NOT NULL
);
"#;

const BASE_TABLES: &[&str] = &[
    "principals",
    "rooms",
    "room_members",
    "resources",
    "room_mutation_heads",
    "resource_states",
    "durable_events",
    "idempotency_records",
];
const V2_PREF_TABLES: &[&str] = &["user_preferences", "room_snapshots"];
const V2_VERSIONED_TABLES: &[&str] = &[
    "terminalq_schema_migrations",
    "durable_event_retention_floors",
];
const V3_TABLES: &[&str] = &["event_dispatch_cursors"];
const V4_TABLES: &[&str] = &[
    "room_settings",
    "room_tombstones",
    "room_member_details",
    "room_invitations",
    "room_messages",
    "room_mandate_versions",
    "room_turns",
    "room_bot_runs",
    "room_handoffs",
    "room_rebrief_links",
    "room_search_documents",
    "room_search_fts",
    "room_search_fts_config",
    "room_search_fts_data",
    "room_search_fts_docsize",
    "room_search_fts_idx",
    "room_pins",
    "room_read_states",
    "room_drafts",
];
const V5_TABLES: &[&str] = &[
    "bots",
    "bot_versions",
    "bot_room_grants",
    "bot_runs",
    "bot_run_leases",
    "tool_manifests",
    "tool_calls",
    "approvals",
    "runtime_audit_records",
];
const V6_TABLES: &[&str] = &[
    "privacy_policy_epochs",
    "service_bindings",
    "service_binding_bot_grants",
    "service_binding_room_grants",
    "service_binding_activity",
    "disclosure_proposals",
    "room_privacy_policies",
    "room_promotion_confirmations",
    "memories",
    "memories_fts",
    "memories_fts_config",
    "memories_fts_data",
    "memories_fts_docsize",
    "memories_fts_idx",
    "memory_suggestions",
    "memory_recall_audit",
    "deletion_jobs",
    "deletion_surface_progress",
    "deletion_dependency_links",
];
const V7_TABLES: &[&str] = &[
    "owner_portfolio_state",
    "owner_portfolio_idempotency",
    "room_chart_snapshots",
    "room_chart_snapshot_idempotency",
];
const V8_TABLES: &[&str] = &["document_blobs", "documents"];
const V9_TABLES: &[&str] = &[
    "document_chunks",
    "document_chunks_fts",
    "document_chunks_fts_config",
    "document_chunks_fts_data",
    "document_chunks_fts_docsize",
    "document_chunks_fts_idx",
    "document_blob_gc_queue",
];
const V9_INDEXES: &[(&str, &str)] = &[
    ("document_chunks_doc_seq_idx", "document_chunks"),
    ("document_chunks_room_scope_idx", "document_chunks"),
    ("document_chunks_doc_page_idx", "document_chunks"),
];
const V9_TRIGGERS: &[(&str, &str)] = &[
    ("document_chunks_fts_insert", "document_chunks"),
    ("document_chunks_fts_delete", "document_chunks"),
    ("document_chunks_fts_update", "document_chunks"),
];
const V10_TABLES: &[&str] = &["thesis_entries", "thesis_idempotency"];
const V10_INDEXES: &[(&str, &str)] = &[
    ("thesis_entries_room_review_idx", "thesis_entries"),
    ("thesis_entries_room_ticker_idx", "thesis_entries"),
    ("thesis_entries_author_room_idx", "thesis_entries"),
];
const V11_TABLES: &[&str] = &["compiled_briefs", "compiled_brief_idempotency"];
const V11_INDEXES: &[(&str, &str)] = &[
    ("compiled_briefs_room_version_idx", "compiled_briefs"),
    ("compiled_briefs_room_compiled_at_idx", "compiled_briefs"),
];
const V12_TABLES: &[&str] = &[
    "room_catalyst_heartbeats",
    "catalyst_heartbeat_runs",
    "room_catalyst_heartbeat_idempotency",
];
const V12_INDEXES: &[(&str, &str)] = &[
    (
        "catalyst_heartbeat_runs_room_status_idx",
        "catalyst_heartbeat_runs",
    ),
    (
        "catalyst_heartbeat_runs_room_dedupe_idx",
        "catalyst_heartbeat_runs",
    ),
    (
        "catalyst_heartbeat_runs_active_dedupe_uidx",
        "catalyst_heartbeat_runs",
    ),
];
const V12_TRIGGERS: &[(&str, &str)] = &[
    ("rooms_default_catalyst_heartbeat", "rooms"),
    ("room_settings_shared_catalyst_opt_in", "room_settings"),
    ("room_members_shared_catalyst_opt_in", "room_members"),
    (
        "catalyst_heartbeat_runs_completed_immutable",
        "catalyst_heartbeat_runs",
    ),
];
const V2_VERSIONED_TRIGGERS: &[(&str, &str)] = &[(
    "room_mutation_heads_create_retention_floor",
    "room_mutation_heads",
)];
const REQUIRED_INDEXES: &[(&str, &str)] = &[
    ("rooms_owner_principal_idx", "rooms"),
    ("room_members_principal_idx", "room_members"),
    ("resources_owner_principal_idx", "resources"),
    ("resources_room_idx", "resources"),
    ("resources_id_room_scope_idx", "resources"),
    ("resource_states_room_idx", "resource_states"),
];
const V2_INDEXES: &[(&str, &str)] = &[("user_preferences_last_room_idx", "user_preferences")];
const V4_INDEXES: &[(&str, &str)] = &[
    ("room_settings_status_expires_idx", "room_settings"),
    ("room_settings_coordinator_idx", "room_settings"),
    ("room_tombstones_pending_purge_idx", "room_tombstones"),
    ("room_member_details_principal_idx", "room_member_details"),
    ("room_member_details_room_status_idx", "room_member_details"),
    ("room_member_details_room_handle_idx", "room_member_details"),
    ("room_invitations_room_status_idx", "room_invitations"),
    ("room_invitations_invitee_status_idx", "room_invitations"),
    ("room_messages_room_seq_idx", "room_messages"),
    ("room_messages_room_root_idx", "room_messages"),
    ("room_messages_room_turn_idx", "room_messages"),
    ("room_mandate_versions_current_idx", "room_mandate_versions"),
    (
        "room_mandate_versions_room_version_idx",
        "room_mandate_versions",
    ),
    ("room_turns_room_status_idx", "room_turns"),
    ("room_turns_room_trigger_idx", "room_turns"),
    ("room_bot_runs_one_active_per_bot_room_idx", "room_bot_runs"),
    ("room_bot_runs_turn_idx", "room_bot_runs"),
    ("room_bot_runs_queue_idx", "room_bot_runs"),
    ("room_handoffs_turn_idx", "room_handoffs"),
    ("room_handoffs_room_parent_run_idx", "room_handoffs"),
    ("room_rebrief_links_room_source_idx", "room_rebrief_links"),
    ("room_rebrief_links_room_mandate_idx", "room_rebrief_links"),
    (
        "room_search_documents_room_seq_idx",
        "room_search_documents",
    ),
    (
        "room_search_documents_room_author_idx",
        "room_search_documents",
    ),
    ("room_pins_personal_target_idx", "room_pins"),
    ("room_pins_room_target_idx", "room_pins"),
    ("room_pins_room_scope_seq_idx", "room_pins"),
    ("room_read_states_principal_idx", "room_read_states"),
    ("room_drafts_principal_idx", "room_drafts"),
];
const V5_INDEXES: &[(&str, &str)] = &[
    ("bots_status_idx", "bots"),
    ("bots_operator_idx", "bots"),
    ("bot_room_grants_bot_idx", "bot_room_grants"),
    ("bot_runs_room_status_idx", "bot_runs"),
    ("bot_runs_turn_idx", "bot_runs"),
    ("bot_runs_root_idx", "bot_runs"),
    ("bot_runs_bot_room_idx", "bot_runs"),
    ("bot_run_leases_expires_idx", "bot_run_leases"),
    ("bot_run_leases_room_idx", "bot_run_leases"),
    ("tool_manifests_status_idx", "tool_manifests"),
    ("tool_calls_run_idx", "tool_calls"),
    ("tool_calls_room_status_idx", "tool_calls"),
    ("tool_calls_tool_version_idx", "tool_calls"),
    ("approvals_owner_status_idx", "approvals"),
    ("approvals_room_run_idx", "approvals"),
    ("approvals_tool_call_idx", "approvals"),
    (
        "runtime_audit_records_occurred_idx",
        "runtime_audit_records",
    ),
    ("runtime_audit_records_room_idx", "runtime_audit_records"),
    ("runtime_audit_records_run_idx", "runtime_audit_records"),
    (
        "runtime_audit_records_principal_idx",
        "runtime_audit_records",
    ),
];
const V6_INDEXES: &[(&str, &str)] = &[
    ("service_bindings_owner_status_idx", "service_bindings"),
    ("service_bindings_owner_provider_idx", "service_bindings"),
    (
        "service_binding_bot_grants_bot_idx",
        "service_binding_bot_grants",
    ),
    (
        "service_binding_room_grants_room_idx",
        "service_binding_room_grants",
    ),
    (
        "service_binding_activity_binding_occurred_idx",
        "service_binding_activity",
    ),
    (
        "disclosure_proposals_owner_status_idx",
        "disclosure_proposals",
    ),
    (
        "disclosure_proposals_room_status_idx",
        "disclosure_proposals",
    ),
    (
        "disclosure_proposals_binding_status_idx",
        "disclosure_proposals",
    ),
    (
        "room_promotion_confirmations_room_idx",
        "room_promotion_confirmations",
    ),
    ("memories_owner_scope_status_idx", "memories"),
    ("memories_room_scope_status_idx", "memories"),
    ("memories_bot_scope_status_idx", "memories"),
    ("memories_supersedes_idx", "memories"),
    ("memories_expires_idx", "memories"),
    ("memory_suggestions_owner_status_idx", "memory_suggestions"),
    ("memory_recall_audit_memory_idx", "memory_recall_audit"),
    ("memory_recall_audit_owner_idx", "memory_recall_audit"),
    ("deletion_jobs_owner_status_idx", "deletion_jobs"),
    ("deletion_jobs_digest_idx", "deletion_jobs"),
    (
        "deletion_surface_progress_pending_idx",
        "deletion_surface_progress",
    ),
    (
        "deletion_dependency_links_source_idx",
        "deletion_dependency_links",
    ),
];
const V4_TRIGGERS: &[(&str, &str)] = &[
    ("rooms_default_settings", "rooms"),
    ("room_members_default_details", "room_members"),
    ("room_settings_coordinator_is_bot_insert", "room_settings"),
    ("room_settings_coordinator_is_bot_update", "room_settings"),
    ("room_settings_revisions_monotonic", "room_settings"),
    ("room_tombstones_immutable_metadata", "room_tombstones"),
    (
        "room_member_details_owner_invariants_insert",
        "room_member_details",
    ),
    (
        "room_member_details_owner_invariants_update",
        "room_member_details",
    ),
    (
        "room_member_details_protect_owner_delete",
        "room_member_details",
    ),
    (
        "room_member_details_human_no_bot_fields_insert",
        "room_member_details",
    ),
    (
        "room_member_details_human_no_bot_fields_update",
        "room_member_details",
    ),
    (
        "room_invitations_inviter_is_human_owner",
        "room_invitations",
    ),
    ("room_invitations_bot_disclosure_insert", "room_invitations"),
    ("room_invitations_bot_disclosure_update", "room_invitations"),
    ("room_invitations_revision_monotonic", "room_invitations"),
    ("room_messages_one_level_thread_root", "room_messages"),
    ("room_messages_same_room_links_insert", "room_messages"),
    ("room_messages_same_room_links_update", "room_messages"),
    (
        "room_messages_immutable_identity_and_author",
        "room_messages",
    ),
    (
        "room_mandate_versions_immutable_content",
        "room_mandate_versions",
    ),
    ("room_turns_initiator_is_human", "room_turns"),
    ("room_turns_immutable_plan_and_monotonic_rev", "room_turns"),
    ("room_bot_runs_bot_is_bot_insert", "room_bot_runs"),
    (
        "room_bot_runs_immutable_and_monotonic_update",
        "room_bot_runs",
    ),
    ("room_handoffs_principals_are_bots", "room_handoffs"),
    (
        "room_handoffs_immutable_identity_and_bounds",
        "room_handoffs",
    ),
    ("room_search_documents_fts_insert", "room_search_documents"),
    ("room_search_documents_fts_delete", "room_search_documents"),
    ("room_search_documents_fts_update", "room_search_documents"),
    ("room_pins_room_scope_requires_owner_insert", "room_pins"),
    ("room_pins_room_scope_requires_owner_update", "room_pins"),
    ("room_read_states_monotonic_cursor", "room_read_states"),
];
const V5_TRIGGERS: &[(&str, &str)] = &[
    ("bots_principals_kind_insert", "bots"),
    ("bots_immutable_identity_and_monotonic_update", "bots"),
    ("bots_no_delete", "bots"),
    ("bots_no_replace_insert", "bots"),
    ("bot_versions_operator_is_human_insert", "bot_versions"),
    ("bot_versions_immutable_update", "bot_versions"),
    ("bot_versions_immutable_delete", "bot_versions"),
    ("bot_versions_no_replace_insert", "bot_versions"),
    ("bot_room_grants_granter_is_human_insert", "bot_room_grants"),
    ("bot_room_grants_granter_is_human_update", "bot_room_grants"),
    ("bot_room_grants_no_replace_insert", "bot_room_grants"),
    ("bot_runs_principals_and_bot_match_insert", "bot_runs"),
    ("bot_runs_immutable_and_monotonic_update", "bot_runs"),
    ("bot_runs_no_delete", "bot_runs"),
    ("bot_runs_no_replace_insert", "bot_runs"),
    ("bot_run_leases_generation_match_insert", "bot_run_leases"),
    (
        "bot_run_leases_generation_monotonic_update",
        "bot_run_leases",
    ),
    ("bot_run_leases_no_replace_insert", "bot_run_leases"),
    ("tool_manifests_approver_is_human_insert", "tool_manifests"),
    ("tool_manifests_immutable_contract_update", "tool_manifests"),
    ("tool_manifests_immutable_delete", "tool_manifests"),
    ("tool_manifests_no_replace_insert", "tool_manifests"),
    ("tool_calls_bot_matches_run_insert", "tool_calls"),
    ("tool_calls_immutable_and_monotonic_update", "tool_calls"),
    ("tool_calls_no_delete", "tool_calls"),
    ("tool_calls_no_replace_insert", "tool_calls"),
    ("approvals_human_principals_insert", "approvals"),
    (
        "approvals_human_authorizer_and_immutable_binding_update",
        "approvals",
    ),
    ("approvals_no_delete", "approvals"),
    ("approvals_no_replace_insert", "approvals"),
    (
        "runtime_audit_records_authorizer_is_human_insert",
        "runtime_audit_records",
    ),
    (
        "runtime_audit_records_append_only_update",
        "runtime_audit_records",
    ),
    (
        "runtime_audit_records_append_only_delete",
        "runtime_audit_records",
    ),
    (
        "runtime_audit_records_no_replace_insert",
        "runtime_audit_records",
    ),
];
const V6_TRIGGERS: &[(&str, &str)] = &[
    (
        "privacy_policy_epochs_owner_is_human_insert",
        "privacy_policy_epochs",
    ),
    (
        "privacy_policy_epochs_monotonic_update",
        "privacy_policy_epochs",
    ),
    ("privacy_policy_epochs_no_delete", "privacy_policy_epochs"),
    (
        "privacy_policy_epochs_no_replace_insert",
        "privacy_policy_epochs",
    ),
    ("service_bindings_validate_insert", "service_bindings"),
    (
        "service_bindings_immutable_and_monotonic_update",
        "service_bindings",
    ),
    ("service_bindings_no_replace_insert", "service_bindings"),
    (
        "service_binding_bot_grants_owner_and_scopes_insert",
        "service_binding_bot_grants",
    ),
    (
        "service_binding_bot_grants_owner_and_scopes_update",
        "service_binding_bot_grants",
    ),
    (
        "service_binding_bot_grants_no_replace_insert",
        "service_binding_bot_grants",
    ),
    (
        "service_binding_room_grants_owner_insert",
        "service_binding_room_grants",
    ),
    (
        "service_binding_room_grants_owner_update",
        "service_binding_room_grants",
    ),
    (
        "service_binding_room_grants_no_replace_insert",
        "service_binding_room_grants",
    ),
    (
        "service_binding_activity_append_only_update",
        "service_binding_activity",
    ),
    (
        "service_binding_activity_append_only_delete",
        "service_binding_activity",
    ),
    (
        "service_binding_activity_no_replace_insert",
        "service_binding_activity",
    ),
    (
        "disclosure_proposals_human_owner_insert",
        "disclosure_proposals",
    ),
    (
        "disclosure_proposals_immutable_binding_and_human_decider_update",
        "disclosure_proposals",
    ),
    (
        "disclosure_proposals_no_replace_insert",
        "disclosure_proposals",
    ),
    (
        "room_privacy_policies_validate_insert",
        "room_privacy_policies",
    ),
    (
        "room_privacy_policies_validate_update",
        "room_privacy_policies",
    ),
    (
        "room_privacy_policies_no_replace_insert",
        "room_privacy_policies",
    ),
    ("rooms_default_privacy_policy", "rooms"),
    (
        "room_promotion_confirmations_owner_is_human_insert",
        "room_promotion_confirmations",
    ),
    ("memories_enforce_author_and_owner_insert", "memories"),
    (
        "memories_enforce_no_bot_upgrade_or_promotion_update",
        "memories",
    ),
    ("memories_no_replace_insert", "memories"),
    ("memories_fts_insert", "memories"),
    ("memories_fts_delete", "memories"),
    ("memories_fts_update", "memories"),
    (
        "memory_suggestions_owner_is_human_insert",
        "memory_suggestions",
    ),
    (
        "memory_suggestions_human_decision_update",
        "memory_suggestions",
    ),
    ("memory_suggestions_no_replace_insert", "memory_suggestions"),
    (
        "memory_recall_audit_append_only_update",
        "memory_recall_audit",
    ),
    (
        "memory_recall_audit_append_only_delete",
        "memory_recall_audit",
    ),
    (
        "memory_recall_audit_no_replace_insert",
        "memory_recall_audit",
    ),
    ("deletion_jobs_owner_is_human_insert", "deletion_jobs"),
    (
        "deletion_jobs_immutable_target_and_monotonic_update",
        "deletion_jobs",
    ),
    ("deletion_jobs_no_delete", "deletion_jobs"),
    ("deletion_jobs_no_replace_insert", "deletion_jobs"),
    (
        "deletion_surface_progress_no_regress_update",
        "deletion_surface_progress",
    ),
    (
        "deletion_surface_progress_no_delete",
        "deletion_surface_progress",
    ),
    (
        "deletion_surface_progress_no_replace_insert",
        "deletion_surface_progress",
    ),
];
const REQUIRED_TRIGGERS: &[(&str, &str)] = &[
    ("rooms_owner_is_human", "rooms"),
    ("rooms_owner_immutable", "rooms"),
    ("rooms_owner_membership", "rooms"),
    (
        "room_members_role_owner_only_for_room_owner",
        "room_members",
    ),
    ("room_members_protect_owner_delete", "room_members"),
    ("room_members_protect_owner_update", "room_members"),
    (
        "room_members_role_owner_only_for_room_owner_update",
        "room_members",
    ),
    ("room_members_owner_role_on_update", "room_members"),
    ("principals_kind_immutable", "principals"),
    ("principals_id_immutable_update", "principals"),
    ("principals_no_replace_kind_mutation", "principals"),
    (
        "principals_room_owner_must_be_human_on_insert",
        "principals",
    ),
    ("room_members_owner_role_on_insert", "room_members"),
    ("rooms_no_replace_owner_change", "rooms"),
    ("resources_no_replace_scope_change", "resources"),
    ("resources_scope_immutable_update", "resources"),
    ("resources_id_immutable_update", "resources"),
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum StoreOpenPlan {
    Empty,
    LegacyBaseline,
    Managed,
}

/// Exclusive process lifetime ownership of one local store.
///
/// The advisory sidecar lock is released automatically when the owning server
/// drops this value, including process termination. SQLite connections remain
/// separate from this descriptor.
#[derive(Debug)]
pub struct LocalStoreOwnership {
    file: File,
}

impl Drop for LocalStoreOwnership {
    fn drop(&mut self) {
        // A child between fork and exec can briefly keep the open file
        // description alive. Release ownership now, even in that window.
        // Closing the file remains the fallback if unlocking fails.
        let _ = FileExt::unlock(&self.file);
    }
}

/// Failure to acquire exclusive ownership of a local store.
#[derive(Debug)]
pub enum StoreOwnershipError {
    AlreadyOwned,
    Io(io::Error),
}

impl fmt::Display for StoreOwnershipError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyOwned => {
                formatter.write_str("local store is already in use by another TerminalQ server")
            }
            Self::Io(error) => write!(formatter, "cannot lock local store: {error}"),
        }
    }
}

impl std::error::Error for StoreOwnershipError {}

/// Opens a private sidecar without following symlinks and acquires a
/// non-blocking exclusive ownership lock before any dispatcher or listener can
/// start. Keeping ownership separate avoids interfering with SQLite's own
/// locking protocol.
pub fn acquire_local_ownership(path: &Path) -> Result<LocalStoreOwnership, StoreOwnershipError> {
    let mut lock_name = path.as_os_str().to_os_string();
    lock_name.push(".owner.lock");
    let file = open_private_store_file(Path::new(&lock_name)).map_err(StoreOwnershipError::Io)?;
    match file.try_lock_exclusive() {
        Ok(()) => Ok(LocalStoreOwnership { file }),
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
            Err(StoreOwnershipError::AlreadyOwned)
        }
        Err(error) => Err(StoreOwnershipError::Io(error)),
    }
}

fn open_private_store_file(path: &Path) -> Result<File, io::Error> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "local store path must be a regular file",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if metadata.nlink() != 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "local store must have exactly one hard link",
            ));
        }
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(file)
}

/// Opens the private local database and installs the current foundation schema.
/// Synthetic startup also seeds the deterministic owner and Night Wire room used
/// by the local browser contract.
pub async fn open_local(path: &Path, seed_night_wire: bool) -> Result<SqlitePool, sqlx::Error> {
    // Validate the SHM sidecar before opening or tightening the real database:
    // SQLite would otherwise follow a pre-existing symlink/hardlink alias when
    // it creates or maps the shared-memory index.
    validate_store_sidecar(
        path,
        "-shm",
        "store recovery sidecars must be regular files",
    )
    .map_err(sqlx::Error::Io)?;
    drop(open_private_store_file(path).map_err(sqlx::Error::Io)?);

    // Inspect a private copy before enabling WAL or running a migration.
    // Unknown, future, partial, or tampered stores must fail without mutating
    // their database image, journal mode or WAL sidecars. Opening a WAL store
    // directly can create `-wal`/`-shm` next to the original image, so the copy
    // carries the database and any recovery sidecars into a private directory
    // and SQLite recovers only that disposable copy.
    let plan = inspect_store_before_open(path).await?;

    let connect = SqliteConnectOptions::new()
        .filename(path)
        .foreign_keys(true)
        .journal_mode(SqliteJournalMode::Wal)
        .busy_timeout(crate::SQLITE_BUSY_TIMEOUT);
    let pool = SqlitePoolOptions::new()
        .max_connections(5)
        .connect_with(connect)
        .await?;

    let initialized = initialize_opened_pool(&pool, plan, seed_night_wire).await;
    if let Err(error) = initialized {
        // Never leave SQLite connections open when returning a failed open to
        // callers that may remove a freshly created store and its sidecars.
        pool.close().await;
        return Err(error);
    }
    Ok(pool)
}

async fn initialize_opened_pool(
    pool: &SqlitePool,
    plan: StoreOpenPlan,
    seed_night_wire: bool,
) -> Result<(), sqlx::Error> {
    let expected_version = i64::from(crate::STORE_SCHEMA_VERSION);
    if plan == StoreOpenPlan::Empty {
        initialize_fresh_store(pool).await?;
    } else {
        if plan == StoreOpenPlan::LegacyBaseline {
            baseline_initial_migration(pool).await?;
        }
        MIGRATOR
            .run(pool)
            .await
            .map_err(|error| sqlx::Error::Protocol(format!("store migration failed: {error}")))?;
        ensure_versioned_migration_tables(pool).await?;
        sqlx::query(&format!("PRAGMA user_version = {expected_version}"))
            .execute(pool)
            .await?;
    }
    validate_schema(pool).await?;
    seed_local_defaults(pool, seed_night_wire).await
}

/// Ensures an already-migrated current-version store also carries the canonical
/// SQLx migration ledger and local seed records before serving requests.
pub async fn ensure_managed_store_ready(
    pool: &SqlitePool,
    seed_night_wire: bool,
) -> Result<(), sqlx::Error> {
    let inspection = crate::migrations::inspect(pool)
        .await
        .map_err(|error| sqlx::Error::Protocol(error.to_string()))?;
    if inspection.version != crate::STORE_SCHEMA_VERSION {
        return Err(incompatible_schema());
    }
    let expected_version = i64::from(crate::STORE_SCHEMA_VERSION);
    let has_ledger: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'table' AND name = '_sqlx_migrations'",
    )
    .fetch_one(pool)
    .await?;
    if has_ledger == 0 {
        let mut script = String::from("BEGIN IMMEDIATE;\n");
        script.push_str(MIGRATION_LEDGER_SQL);
        for migration in MIGRATOR
            .iter()
            .filter(|migration| migration.version <= expected_version)
        {
            let description = migration.description.as_ref().replace('\'', "''");
            let checksum = migration.checksum.iter().fold(
                String::with_capacity(migration.checksum.len() * 2),
                |mut hex, byte| {
                    use std::fmt::Write;
                    let _ = write!(hex, "{byte:02x}");
                    hex
                },
            );
            script.push_str(&format!(
                "INSERT OR IGNORE INTO _sqlx_migrations \
                 (version, description, success, checksum, execution_time) \
                 VALUES ({}, '{}', TRUE, X'{}', 0);\n",
                migration.version, description, checksum
            ));
        }
        script.push_str("COMMIT;\n");
        sqlx::raw_sql(&script).execute(pool).await?;
    }
    validate_schema(pool).await?;
    seed_local_defaults(pool, seed_night_wire).await
}

async fn seed_local_defaults(pool: &SqlitePool, seed_night_wire: bool) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at) \
         VALUES (?, 'human', ?, ?)",
    )
    .bind(SEED_OWNER_PRINCIPAL_ID)
    .bind(SEED_OWNER_DISPLAY_NAME)
    .bind(SEED_CREATED_AT)
    .execute(pool)
    .await?;
    if seed_night_wire {
        sqlx::query(
            "INSERT OR IGNORE INTO rooms (id, owner_principal_id, title, created_at) \
             VALUES (?, ?, ?, ?)",
        )
        .bind(SEED_ROOM_ID)
        .bind(SEED_OWNER_PRINCIPAL_ID)
        .bind(SEED_ROOM_TITLE)
        .bind(SEED_CREATED_AT)
        .execute(pool)
        .await?;
    }
    Ok(())
}

async fn ensure_versioned_migration_tables(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    let has_versioned: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_schema \
         WHERE type = 'table' AND name = 'terminalq_schema_migrations'",
    )
    .fetch_one(pool)
    .await?;
    let mut script = String::from("BEGIN IMMEDIATE;\n");
    if has_versioned == 0 {
        script.push_str(crate::migrations::VERSIONED_MIGRATION);
        script.push('\n');
    }
    for migration in crate::migrations::MIGRATIONS.iter().copied() {
        let checksum = Sha256::digest(migration.sql.as_bytes());
        let checksum_hex = checksum.iter().fold(
            String::with_capacity(checksum.len() * 2),
            |mut hex, byte| {
                use std::fmt::Write;
                let _ = write!(hex, "{byte:02x}");
                hex
            },
        );
        let name = migration.name.replace('\'', "''");
        script.push_str(&format!(
            "INSERT OR IGNORE INTO terminalq_schema_migrations (version, name, checksum) \
             VALUES ({}, '{}', X'{}');\n",
            migration.version, name, checksum_hex
        ));
    }
    script.push_str("COMMIT;\n");
    sqlx::raw_sql(&script).execute(pool).await?;
    Ok(())
}

struct InspectionCopy {
    directory: PathBuf,
    store: PathBuf,
}

impl InspectionCopy {
    fn create(source: &Path) -> io::Result<Self> {
        let directory = create_private_inspection_directory()?;
        let store = directory.join("store.sqlite3");
        if let Err(error) = copy_store_files(source, &store) {
            let _ = std::fs::remove_dir_all(&directory);
            return Err(error);
        }
        Ok(Self { directory, store })
    }

    fn store_path(&self) -> &Path {
        &self.store
    }
}

impl Drop for InspectionCopy {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

fn create_private_inspection_directory() -> io::Result<PathBuf> {
    let base = std::env::temp_dir();
    for _ in 0..64 {
        let sequence = INSPECTION_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = base.join(format!(
            ".terminalq-store-inspect-{}-{sequence}",
            std::process::id()
        ));
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        match builder.create(&path) {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "cannot allocate a private store inspection directory",
    ))
}

fn copy_store_files(source: &Path, destination: &Path) -> io::Result<()> {
    copy_regular_file(source, destination, "synthetic store")?;
    for suffix in ["-wal", "-journal", "-shm"] {
        let source_sidecar = appended_path(source, suffix);
        match std::fs::symlink_metadata(&source_sidecar) {
            Ok(metadata) => {
                if sidecar_unlinked(&metadata) {
                    continue;
                }
                if metadata.file_type().is_symlink() || !metadata.is_file() {
                    return Err(unsafe_path("store recovery sidecars must be regular files"));
                }
                let destination_sidecar = appended_path(destination, suffix);
                copy_regular_file(&source_sidecar, &destination_sidecar, "store sidecar")?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn copy_regular_file(source: &Path, destination: &Path, label: &'static str) -> io::Result<()> {
    let metadata = std::fs::symlink_metadata(source)?;
    validate_regular_single_link(&metadata, label)?;
    let mut source_options = OpenOptions::new();
    source_options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        source_options.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    let mut source_file = source_options.open(source)?;
    if !source_file.metadata()?.is_file() {
        return Err(unsafe_path(label));
    }
    let mut destination_options = OpenOptions::new();
    destination_options.write(true).create_new(true);
    configure_private_nofollow(&mut destination_options);
    let mut destination_file = destination_options.open(destination)?;
    io::copy(&mut source_file, &mut destination_file)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        destination_file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

fn appended_path(path: &Path, suffix: &str) -> PathBuf {
    let mut suffixed = path.as_os_str().to_os_string();
    suffixed.push(suffix);
    PathBuf::from(suffixed)
}

fn unsafe_path(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn configure_private_nofollow(options: &mut OpenOptions) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
}

fn validate_regular_single_link(
    metadata: &std::fs::Metadata,
    message: &'static str,
) -> io::Result<()> {
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(unsafe_path(message));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() != 1 {
            return Err(unsafe_path(message));
        }
    }
    Ok(())
}

pub(crate) fn validate_store_sidecar(
    path: &Path,
    suffix: &str,
    message: &'static str,
) -> io::Result<()> {
    let sidecar = appended_path(path, suffix);
    let before = match std::fs::symlink_metadata(&sidecar) {
        Ok(metadata) if sidecar_unlinked(&metadata) => return Ok(()),
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    validate_regular_single_link(&before, message)?;
    let mut options = OpenOptions::new();
    options.read(true);
    configure_private_nofollow(&mut options);
    let file = match options.open(&sidecar) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let opened = file.metadata()?;
    let current = match std::fs::symlink_metadata(&sidecar) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if sidecar_unlinked(&opened) || sidecar_unlinked(&current) {
        return Ok(());
    }
    validate_regular_single_link(&opened, message)?;
    validate_regular_single_link(&current, message)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if before.dev() != opened.dev()
            || before.ino() != opened.ino()
            || before.dev() != current.dev()
            || before.ino() != current.ino()
        {
            return Err(unsafe_path(message));
        }
    }
    Ok(())
}

/// A concurrent SQLite connection close may unlink a sidecar while path
/// metadata is being read; `nlink == 0` means the entry is already gone.
fn sidecar_unlinked(metadata: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        metadata.nlink() == 0
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        false
    }
}

async fn inspect_store_before_open(path: &Path) -> Result<StoreOpenPlan, sqlx::Error> {
    let copy = InspectionCopy::create(path).map_err(sqlx::Error::Io)?;
    let inspect = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(copy.store_path())
                .foreign_keys(true)
                .busy_timeout(crate::SQLITE_BUSY_TIMEOUT),
        )
        .await;
    let result = match inspect {
        Ok(pool) => {
            let plan = inspect_schema_before_open(&pool).await;
            pool.close().await;
            plan
        }
        Err(error) => Err(error),
    };
    drop(copy);
    result
}

/// Installs a fresh database schema, migration ledger and compatibility
/// version marker in one transaction. A crash or failure leaves an empty
/// database rather than a partially initialized ledger or schema.
async fn initialize_fresh_store(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    let expected_version = i64::from(crate::STORE_SCHEMA_VERSION);
    let mut script = String::new();
    script.push_str("BEGIN IMMEDIATE;\n");
    script.push_str(MIGRATION_LEDGER_SQL);
    for migration in MIGRATOR
        .iter()
        .filter(|migration| migration.version <= expected_version)
    {
        script.push_str(migration.sql.as_ref());
        script.push('\n');
        if migration.version == 2 {
            script.push_str(crate::migrations::VERSIONED_MIGRATION);
            script.push('\n');
        }
        let description = migration.description.as_ref().replace('\'', "''");
        let checksum = migration.checksum.iter().fold(
            String::with_capacity(migration.checksum.len() * 2),
            |mut hex, byte| {
                use std::fmt::Write;
                let _ = write!(hex, "{byte:02x}");
                hex
            },
        );
        script.push_str(&format!(
            "INSERT INTO _sqlx_migrations \
             (version, description, success, checksum, execution_time) \
             VALUES ({}, '{}', TRUE, X'{}', 0);\n",
            migration.version, description, checksum
        ));
    }
    for migration in crate::migrations::MIGRATIONS
        .iter()
        .copied()
        .filter(|migration| i64::from(migration.version) <= expected_version)
    {
        let checksum = Sha256::digest(migration.sql.as_bytes());
        let checksum_hex = checksum.iter().fold(
            String::with_capacity(checksum.len() * 2),
            |mut hex, byte| {
                use std::fmt::Write;
                let _ = write!(hex, "{byte:02x}");
                hex
            },
        );
        let name = migration.name.replace('\'', "''");
        script.push_str(&format!(
            "INSERT INTO terminalq_schema_migrations (version, name, checksum) \
             VALUES ({}, '{}', X'{}');\n",
            migration.version, name, checksum_hex
        ));
    }
    script.push_str(&format!(
        "PRAGMA user_version = {expected_version};\nCOMMIT;\n"
    ));
    sqlx::raw_sql(&script).execute(pool).await?;
    Ok(())
}

async fn inspect_schema_before_open(pool: &SqlitePool) -> Result<StoreOpenPlan, sqlx::Error> {
    let version: i64 = sqlx::query_scalar("PRAGMA user_version")
        .fetch_one(pool)
        .await?;
    let expected_version = i64::from(crate::STORE_SCHEMA_VERSION);
    if version < 0 || version > expected_version {
        return Err(sqlx::Error::Protocol(format!(
            "incompatible store schema version {version}; expected at most {expected_version}"
        )));
    }

    let application_tables = application_table_names(pool).await?;
    let has_ledger = has_schema_object(pool, "table", "_sqlx_migrations").await?;
    if version == 0 && application_tables.is_empty() && !has_ledger {
        return Ok(StoreOpenPlan::Empty);
    }
    if has_ledger {
        // Validate the ledger table itself before reading any version or
        // checksum from it. A weakened lookalike must never authorize crash
        // recovery or schema baselining.
        validate_migration_ledger_definition(pool).await?;
        // SQLx commits each migration and its ledger row atomically, while the
        // compatibility PRAGMA is updated afterward. A process crash may
        // therefore leave user_version behind the authoritative ledger.
        let ledger_version = migration_ledger_version(pool).await?;
        if version > ledger_version {
            return Err(incompatible_schema());
        }
        let schema_version = u32::try_from(ledger_version).map_err(|_| incompatible_schema())?;
        validate_exact_application_tables(&application_tables, schema_version)?;
        validate_required_schema(pool, schema_version).await?;
        validate_migration_ledger(pool, ledger_version).await?;
        if schema_version >= 3 {
            crate::migrations::validate_migration_history_on_pool(pool, schema_version)
                .await
                .map_err(|_| incompatible_schema())?;
            crate::migrations::validate_retention_floors_on_pool(pool, schema_version)
                .await
                .map_err(|_| incompatible_schema())?;
        }
        return Ok(StoreOpenPlan::Managed);
    }

    // Pre-SQLx v0/v1 stores are accepted only when they are the exact immutable
    // initial schema. Baselining records migration 0001's canonical checksum so
    // normal SQLx migration validation remains authoritative afterward.
    if version == 0 || version == 1 {
        validate_exact_application_tables(&application_tables, 1)?;
        validate_required_schema(pool, 1).await?;
        return Ok(StoreOpenPlan::LegacyBaseline);
    }

    Err(incompatible_schema())
}

async fn baseline_initial_migration(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    let initial = MIGRATOR
        .iter()
        .find(|migration| migration.version == 1)
        .ok_or_else(incompatible_schema)?;
    let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
    sqlx::query(
        "CREATE TABLE _sqlx_migrations (\
             version BIGINT PRIMARY KEY, \
             description TEXT NOT NULL, \
             installed_on TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP, \
             success BOOLEAN NOT NULL, \
             checksum BLOB NOT NULL, \
             execution_time BIGINT NOT NULL\
         )",
    )
    .execute(&mut *transaction)
    .await?;
    sqlx::query(
        "INSERT INTO _sqlx_migrations \
         (version, description, success, checksum, execution_time) \
         VALUES (?, ?, TRUE, ?, 0)",
    )
    .bind(initial.version)
    .bind(initial.description.as_ref())
    .bind(initial.checksum.as_ref())
    .execute(&mut *transaction)
    .await?;
    transaction.commit().await
}

async fn validate_schema(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    let version: i64 = sqlx::query_scalar("PRAGMA user_version")
        .fetch_one(pool)
        .await?;
    if version != i64::from(crate::STORE_SCHEMA_VERSION) {
        return Err(sqlx::Error::Protocol(format!(
            "incompatible store schema version {version}; expected {}",
            crate::STORE_SCHEMA_VERSION
        )));
    }
    let application_tables = application_table_names(pool).await?;
    validate_exact_application_tables(&application_tables, crate::STORE_SCHEMA_VERSION)?;
    validate_required_schema(pool, crate::STORE_SCHEMA_VERSION).await?;
    validate_migration_ledger(pool, version).await?;
    crate::migrations::validate_migration_history_on_pool(pool, crate::STORE_SCHEMA_VERSION)
        .await
        .map_err(|_| incompatible_schema())?;
    crate::migrations::validate_retention_floors_on_pool(pool, crate::STORE_SCHEMA_VERSION)
        .await
        .map_err(|_| incompatible_schema())
}

async fn application_table_names(pool: &SqlitePool) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT name FROM sqlite_schema \
         WHERE type = 'table' \
           AND name NOT LIKE 'sqlite_%' \
           AND name <> '_sqlx_migrations' \
         ORDER BY name",
    )
    .fetch_all(pool)
    .await
}

fn validate_exact_application_tables(
    actual: &[String],
    schema_version: u32,
) -> Result<(), sqlx::Error> {
    let matches_layout = |include_v2_versioned: bool| {
        let mut expected: Vec<&str> = BASE_TABLES.to_vec();
        if schema_version >= 2 {
            expected.extend_from_slice(V2_PREF_TABLES);
            if include_v2_versioned {
                expected.extend_from_slice(V2_VERSIONED_TABLES);
            }
        }
        if schema_version >= 3 {
            expected.extend_from_slice(V3_TABLES);
        }
        if schema_version >= 4 {
            expected.extend_from_slice(V4_TABLES);
        }
        if schema_version >= 5 {
            expected.extend_from_slice(V5_TABLES);
        }
        if schema_version >= 6 {
            expected.extend_from_slice(V6_TABLES);
        }
        if schema_version >= 7 {
            expected.extend_from_slice(V7_TABLES);
        }
        if schema_version >= 8 {
            expected.extend_from_slice(V8_TABLES);
        }
        if schema_version >= 9 {
            expected.extend_from_slice(V9_TABLES);
        }
        if schema_version >= 10 {
            expected.extend_from_slice(V10_TABLES);
        }
        if schema_version >= 11 {
            expected.extend_from_slice(V11_TABLES);
        }
        if schema_version >= 12 {
            expected.extend_from_slice(V12_TABLES);
        }
        expected.sort_unstable();
        actual.len() == expected.len()
            && actual
                .iter()
                .zip(expected.iter())
                .all(|(actual, expected)| actual.as_str() == *expected)
    };

    if matches_layout(true) || (schema_version == 2 && matches_layout(false)) {
        Ok(())
    } else {
        Err(incompatible_schema())
    }
}

async fn validate_required_schema(
    pool: &SqlitePool,
    schema_version: u32,
) -> Result<(), sqlx::Error> {
    let integrity: String = sqlx::query_scalar("PRAGMA quick_check")
        .fetch_one(pool)
        .await?;
    if integrity != "ok" {
        return Err(sqlx::Error::Protocol(
            "local store integrity check failed".to_owned(),
        ));
    }

    let has_v2_versioned = if schema_version >= 3 {
        true
    } else if schema_version == 2 {
        has_schema_object(pool, "table", "terminalq_schema_migrations").await?
    } else {
        false
    };

    for name in BASE_TABLES.iter().copied() {
        require_schema_object(pool, "table", name, name).await?;
    }
    if schema_version >= 2 {
        for name in V2_PREF_TABLES.iter().copied() {
            require_schema_object(pool, "table", name, name).await?;
        }
        if has_v2_versioned {
            for name in V2_VERSIONED_TABLES.iter().copied() {
                require_schema_object(pool, "table", name, name).await?;
            }
        }
    }
    if schema_version >= 3 {
        for name in V3_TABLES.iter().copied() {
            require_schema_object(pool, "table", name, name).await?;
        }
    }
    if schema_version >= 4 {
        for name in V4_TABLES.iter().copied() {
            require_schema_object(pool, "table", name, name).await?;
        }
    }
    if schema_version >= 5 {
        for name in V5_TABLES.iter().copied() {
            require_schema_object(pool, "table", name, name).await?;
        }
    }
    if schema_version >= 6 {
        for name in V6_TABLES.iter().copied() {
            require_schema_object(pool, "table", name, name).await?;
        }
    }
    if schema_version >= 7 {
        for name in V7_TABLES.iter().copied() {
            require_schema_object(pool, "table", name, name).await?;
        }
    }
    if schema_version >= 8 {
        for name in V8_TABLES.iter().copied() {
            require_schema_object(pool, "table", name, name).await?;
        }
    }
    if schema_version >= 9 {
        for name in V9_TABLES.iter().copied() {
            require_schema_object(pool, "table", name, name).await?;
        }
    }
    if schema_version >= 10 {
        for name in V10_TABLES.iter().copied() {
            require_schema_object(pool, "table", name, name).await?;
        }
    }
    if schema_version >= 11 {
        for name in V11_TABLES.iter().copied() {
            require_schema_object(pool, "table", name, name).await?;
        }
    }
    if schema_version >= 12 {
        for name in V12_TABLES.iter().copied() {
            require_schema_object(pool, "table", name, name).await?;
        }
    }
    for (name, table) in REQUIRED_INDEXES.iter().copied() {
        require_schema_object(pool, "index", name, table).await?;
    }
    if schema_version >= 2 {
        for (name, table) in V2_INDEXES.iter().copied() {
            require_schema_object(pool, "index", name, table).await?;
        }
    }
    if schema_version >= 4 {
        for (name, table) in V4_INDEXES.iter().copied() {
            require_schema_object(pool, "index", name, table).await?;
        }
    }
    if schema_version >= 5 {
        for (name, table) in V5_INDEXES.iter().copied() {
            require_schema_object(pool, "index", name, table).await?;
        }
    }
    if schema_version >= 6 {
        for (name, table) in V6_INDEXES.iter().copied() {
            require_schema_object(pool, "index", name, table).await?;
        }
    }
    if schema_version >= 9 {
        for (name, table) in V9_INDEXES.iter().copied() {
            require_schema_object(pool, "index", name, table).await?;
        }
    }
    if schema_version >= 10 {
        for (name, table) in V10_INDEXES.iter().copied() {
            require_schema_object(pool, "index", name, table).await?;
        }
    }
    if schema_version >= 11 {
        for (name, table) in V11_INDEXES.iter().copied() {
            require_schema_object(pool, "index", name, table).await?;
        }
    }
    if schema_version >= 12 {
        for (name, table) in V12_INDEXES.iter().copied() {
            require_schema_object(pool, "index", name, table).await?;
        }
    }
    for (name, table) in REQUIRED_TRIGGERS.iter().copied() {
        require_schema_object(pool, "trigger", name, table).await?;
    }
    if has_v2_versioned {
        for (name, table) in V2_VERSIONED_TRIGGERS.iter().copied() {
            require_schema_object(pool, "trigger", name, table).await?;
        }
    }
    if schema_version >= 4 {
        for (name, table) in V4_TRIGGERS.iter().copied() {
            require_schema_object(pool, "trigger", name, table).await?;
        }
    }
    if schema_version >= 5 {
        for (name, table) in V5_TRIGGERS.iter().copied() {
            require_schema_object(pool, "trigger", name, table).await?;
        }
    }
    if schema_version >= 6 {
        for (name, table) in V6_TRIGGERS.iter().copied() {
            require_schema_object(pool, "trigger", name, table).await?;
        }
    }
    if schema_version >= 9 {
        for (name, table) in V9_TRIGGERS.iter().copied() {
            require_schema_object(pool, "trigger", name, table).await?;
        }
    }
    if schema_version >= 12 {
        for (name, table) in V12_TRIGGERS.iter().copied() {
            require_schema_object(pool, "trigger", name, table).await?;
        }
    }
    validate_room_scope_unique_index(pool).await?;
    validate_schema_object_definitions(pool, schema_version, has_v2_versioned).await?;

    // Resolve every column used by startup, authorization and durable events
    // before the listener or browser is visible.
    for probe in [
        "SELECT id, kind, display_name, created_at FROM principals LIMIT 0",
        "SELECT id, owner_principal_id, title, created_at FROM rooms LIMIT 0",
        "SELECT room_id, principal_id, role FROM room_members LIMIT 0",
        "SELECT id, owner_principal_id, room_id, created_at FROM resources LIMIT 0",
        "SELECT room_id, revision, last_event_sequence FROM room_mutation_heads LIMIT 0",
        "SELECT resource_id, room_id, revision, state_json, updated_at FROM resource_states LIMIT 0",
        "SELECT event_id, room_id, room_sequence, event_type, entity_id, entity_revision, cause_kind, actor_principal_id, occurred_at, payload_json FROM durable_events LIMIT 0",
        "SELECT principal_id, room_id, operation, idempotency_key, request_fingerprint, resource_id, room_revision, entity_revision, first_event_sequence, last_event_sequence, created_at FROM idempotency_records LIMIT 0",
    ] {
        sqlx::query(probe).fetch_optional(pool).await?;
    }
    if schema_version >= 2 {
        for probe in [
            "SELECT principal_id, last_selected_room_id, revision, updated_at FROM user_preferences LIMIT 0",
            "SELECT room_id, revision, snapshot_json, updated_at FROM room_snapshots LIMIT 0",
        ] {
            sqlx::query(probe).fetch_optional(pool).await?;
        }
        if has_v2_versioned {
            for probe in [
                "SELECT version, name, checksum FROM terminalq_schema_migrations LIMIT 0",
                "SELECT room_id, first_retained_sequence FROM durable_event_retention_floors LIMIT 0",
            ] {
                sqlx::query(probe).fetch_optional(pool).await?;
            }
        }
    }
    if schema_version >= 3 {
        sqlx::query("SELECT room_id, last_dispatched_sequence FROM event_dispatch_cursors LIMIT 0")
            .fetch_optional(pool)
            .await?;
    }
    if schema_version >= 4 {
        for probe in [
            "SELECT room_id, profile, purpose, preset_id, room_kind, room_status, reply_policy_mode, coordinator_principal_id, allow_broadcast, allow_handoffs, max_active_turns_per_bot, max_bot_replies_per_message, max_handoff_hops, max_runs_per_turn, max_tool_calls_per_turn, token_budget, run_timeout_seconds, policy_revision, roster_revision, durable_memory_enabled, backup_excluded, shared_human_rooms_enabled, temporary_ttl_hours, purge_within_minutes, expires_at, archived_at, updated_at FROM room_settings LIMIT 0",
            "SELECT room_id, expired_at, purged_at, policy_reason FROM room_tombstones LIMIT 0",
            "SELECT room_id, principal_id, room_role, status, history_visible_from_seq, handle, specialty, availability_status, availability_label, operator_name, processing_destination, requested_capabilities_json, effective_permissions_json, personal_resource_access_granted, private_publish_permission_granted, joined_at, removed_at FROM room_member_details LIMIT 0",
            "SELECT invitation_id, room_id, invitation_code, invitee_principal_id, invited_by_principal_id, room_role, status, revision, history_mode, history_visible_from_seq, history_visible_through_seq, history_boundary_summary, included_context_summary, bot_disclosure_json, owner_confirmed_disclosure, revoke_reason, created_at, expires_at, resolved_at FROM room_invitations LIMIT 0",
            "SELECT contribution_id, room_id, room_seq, message_order, revision, author_principal_id, contribution_kind, title, body, summary, status, stance, root_contribution_id, parent_contribution_id, addressing_mode, audience_json, addressed_principal_ids_json, turn_id, bot_run_id, handoff_id, starter_id, created_at FROM room_messages LIMIT 0",
            "SELECT artifact_id, room_id, version, revision, status, risk_band, horizon, coverage, summary, supersedes_artifact_id, linked_briefing_artifact_id, changed_fields_json, created_by_principal_id, created_at FROM room_mandate_versions LIMIT 0",
            "SELECT turn_id, room_id, revision, initiator_principal_id, trigger_contribution_id, root_contribution_id, status, input_cutoff_seq, policy_revision, roster_revision, mandate_version_id, rebrief_of_artifact_id, planned_bot_principal_ids_json, missing_contributions_json, max_bot_replies, max_handoff_hops, max_runs, max_tool_calls, token_budget, run_timeout_seconds, bot_replies_used, max_hop_depth_used, runs_used, tool_calls_used, tokens_used, elapsed_ms, coordinator_synthesis_contribution_id, created_at, updated_at, settled_at FROM room_turns LIMIT 0",
            "SELECT run_id, turn_id, room_id, bot_principal_id, status, revision, execution_generation, queue_position, parent_run_id, hop_depth, input_cutoff_seq, contribution_id, failure_reason, tool_calls_used, tokens_used, started_at, completed_at, created_at FROM room_bot_runs LIMIT 0",
            "SELECT handoff_id, turn_id, room_id, requester_principal_id, target_principal_id, task, parent_run_id, originating_message_id, child_run_id, result_contribution_id, hop_depth, status, rejection_reason, created_at FROM room_handoffs LIMIT 0",
            "SELECT rebrief_id, room_id, source_briefing_artifact_id, mandate_artifact_id, turn_id, result_briefing_artifact_id, changed_inputs_json, created_by_principal_id, created_at FROM room_rebrief_links LIMIT 0",
            "SELECT doc_id, hit_id, room_id, kind, entity_id, room_seq, author_principal_id, author_display_name, title, body, created_at FROM room_search_documents LIMIT 0",
            "SELECT title, body, author_display_name FROM room_search_fts LIMIT 0",
            "SELECT pin_id, room_id, scope, owner_principal_id, target_kind, target_id, target_seq, revision, label, created_by_principal_id, created_at FROM room_pins LIMIT 0",
            "SELECT room_id, principal_id, last_read_seq, reading_position_contribution_id, unread_replies, unread_mentions, unread_approvals, revision, updated_at FROM room_read_states LIMIT 0",
            "SELECT room_id, principal_id, body, parent_contribution_id, addressing_json, starter_id, updated_at FROM room_drafts LIMIT 0",
        ] {
            sqlx::query(probe).fetch_optional(pool).await?;
        }
    }
    if schema_version >= 5 {
        for probe in [
            "SELECT bot_id, principal_id, operator_principal_id, status, current_version, revision, created_at, updated_at, disabled_at FROM bots LIMIT 0",
            "SELECT bot_id, version, operator_principal_id, display_name, role, instructions, instructions_summary, instructions_digest, harness_id, model_provider_alias, model_id, declared_capabilities_json, required_tools_json, supported_output_types_json, processing_policy_json, default_destination_kind, paid_api_disabled_in_v1, created_at FROM bot_versions LIMIT 0",
            "SELECT room_id, bot_id, policy_revision, granted_capabilities_json, denied_capabilities_json, allowed_tool_ids_json, effective_processing_policy_json, personal_resource_access_granted, private_publish_permission_granted, granted_by_principal_id, updated_at FROM bot_room_grants LIMIT 0",
            "SELECT run_id, turn_id, room_id, bot_id, bot_version, bot_principal_id, initiating_principal_id, parent_run_id, root_run_id, status, revision, execution_generation, execution_mode, selected_harness_id, actual_harness_id, selected_model_id, actual_model_id, destination_kind, destination_json, policy_revision, remaining_time_ms, remaining_tokens, remaining_tool_calls, remaining_handoffs, elapsed_ms, tokens_used, tool_calls_used, has_uncertain_external_effect, completion_outcome, context_receipt_json, contribution_id, failure_code, failure_detail, started_at, completed_at, created_at, updated_at FROM bot_runs LIMIT 0",
            "SELECT run_id, room_id, lease_owner, execution_generation, acquired_at, heartbeat_at, expires_at FROM bot_run_leases LIMIT 0",
            "SELECT tool_id, version, revision, status, display_name, description, effect_class, required_scopes_json, service_dependencies_json, allowed_destinations_json, approval_required, input_schema_digest, output_schema_digest, input_schema_summary, output_schema_summary, resource_limits_json, container_isolation_required, approved_by_principal_id, created_at, updated_at, disabled_at FROM tool_manifests LIMIT 0",
            "SELECT tool_call_id, run_id, turn_id, room_id, bot_id, bot_version, tool_id, tool_version, status, revision, execution_generation, execution_mode, canonical_args_digest, safe_input_summary, outcome_summary, approval_id, evidence_ids_json, calculation_lineage_json, isolation_json, tokens_used, duration_ms, estimated_cost_micros, currency, quota_bucket, post_revocation_redacted, warnings_json, requested_at, started_at, completed_at FROM tool_calls LIMIT 0",
            "SELECT approval_id, binding_ref, room_id, turn_id, run_id, tool_call_id, requester_bot_id, requester_bot_version, requester_display_name, owner_principal_id, acting_principal_id, tool_id, tool_version, canonical_args_digest, target_resource_id, disclosure_audience_kind, disclosure_principal_id, disclosure_room_id, destination_kind, destination_json, policy_revision, max_uses, uses_consumed, purpose, action_summary, affected_resource_summary, safe_input_summary, status, revision, authorizer_principal_id, decision, decision_policy_revision, decision_note, decided_at, expires_at, created_at, updated_at FROM approvals LIMIT 0",
            "SELECT audit_event_id, room_id, principal_id, authorizer_principal_id, bot_id, bot_version, run_id, execution_generation, tool_id, tool_version, tool_call_id, approval_id, action_kind, policy_decision, policy_revision, outcome_code, outcome_summary, redacted, occurred_at FROM runtime_audit_records LIMIT 0",
        ] {
            sqlx::query(probe).fetch_optional(pool).await?;
        }
    }
    if schema_version >= 6 {
        for probe in [
            "SELECT owner_principal_id, policy_version, revocation_epoch, updated_at FROM privacy_policy_epochs LIMIT 0",
            "SELECT binding_id, owner_principal_id, provider, account_ref, account_label, granted_scopes_json, read_only, status, vault_ref, vault_status, processing_policy_json, expires_at, revoked_at, revocation_reason, revocation_epoch, policy_version, revision, created_at, updated_at FROM service_bindings LIMIT 0",
            "SELECT binding_id, bot_id, granted_scopes_json, granted_by_principal_id, policy_version, created_at, updated_at FROM service_binding_bot_grants LIMIT 0",
            "SELECT binding_id, room_id, granted_by_principal_id, policy_version, created_at FROM service_binding_room_grants LIMIT 0",
            "SELECT activity_id, binding_id, actor_principal_id, bot_id, room_id, run_id, outcome, summary, policy_version, occurred_at FROM service_binding_activity LIMIT 0",
            "SELECT disclosure_id, owner_principal_id, requester_bot_id, requester_display_name, initiating_principal_id, source_binding_id, source_run_id, destination_room_id, audience_scope, proposed_summary, content_sha256, non_recallable_notice, processing_destination_json, policy_version, status, revision, expires_at, decider_principal_id, decision, decision_policy_version, non_recallable_acknowledged, decision_note, decided_at, published_contribution_id, invalidation_reason, created_at, updated_at FROM disclosure_proposals LIMIT 0",
            "SELECT room_id, policy_version, memory_capture_mode, memory_recall_enabled, allow_service_invocations, allowed_service_providers_json, default_disclosure_requires_approval, local_only_processing, paid_ai_disabled_in_v1, temporary_survival_notice, updated_by_principal_id, updated_at FROM room_privacy_policies LIMIT 0",
            "SELECT promotion_id, room_id, confirmed_by_principal_id, retained_content_ids_json, retained_memory_scope, audience_scope, retention_policy, policy_version, confirmed_at FROM room_promotion_confirmations LIMIT 0",
            "SELECT memory_rowid, memory_id, owner_principal_id, subject, content, scope, visibility, author_principal_id, origin_evidence_ref, capture_method, confidence, confirmation_status, status, excluded_from_recall, version, revision, policy_version, supersedes_memory_id, superseded_by_memory_id, room_id, bot_id, recall_count, expires_at, created_at, updated_at, updated_by_principal_id FROM memories LIMIT 0",
            "SELECT subject, content FROM memories_fts LIMIT 0",
            "SELECT suggestion_id, owner_principal_id, proposing_bot_id, proposing_bot_display_name, room_id, source_run_id, origin_evidence_ref, proposed_subject, proposed_content, proposed_scope, confidence, status, revision, created_memory_id, decided_by_principal_id, expires_at, created_at, updated_at FROM memory_suggestions LIMIT 0",
            "SELECT recall_id, memory_id, owner_principal_id, memory_version, consuming_bot_id, execution_id, room_id, authorization_outcome, policy_version, recalled_at FROM memory_recall_audit LIMIT 0",
            "SELECT deletion_id, owner_principal_id, target_kind, target_id_digest, status, immediately_unavailable, conversation_history_unaffected, purge_target_seconds, backup_retention_days, backup_retention_notice, revision, requested_at, updated_at, completed_at FROM deletion_jobs LIMIT 0",
            "SELECT deletion_id, surface, status, updated_at FROM deletion_surface_progress LIMIT 0",
            "SELECT source_kind, source_id_digest, derivative_surface, derivative_ref, created_at FROM deletion_dependency_links LIMIT 0",
        ] {
            sqlx::query(probe).fetch_optional(pool).await?;
        }
    }
    if schema_version >= 7 {
        for probe in [
            "SELECT mode, owner_principal_id, revision, base_currency, single_name_cap_tenths_pct, target_equity_tenths_pct, target_fixed_income_tenths_pct, target_cash_tenths_pct, positions_json, updated_at FROM owner_portfolio_state LIMIT 0",
            "SELECT mode, owner_principal_id, idempotency_key, request_sha256, response_json, created_at FROM owner_portfolio_idempotency LIMIT 0",
            "SELECT snapshot_id, room_id, contribution_id, author_principal_id, view, card_json, content_sha256, disclosure_id, created_at FROM room_chart_snapshots LIMIT 0",
            "SELECT room_id, principal_id, idempotency_key, request_sha256, response_json, created_at FROM room_chart_snapshot_idempotency LIMIT 0",
        ] {
            sqlx::query(probe).fetch_optional(pool).await?;
        }
    }
    if schema_version >= 8 {
        for probe in [
            "SELECT sha256, byte_size, ref_count, relative_path, created_at FROM document_blobs LIMIT 0",
            "SELECT document_id, room_id, owner_principal_id, filename, mime_type, kind, scope, sha256, byte_size, extraction_status, unit_count, chunk_count, license_class, warnings_json, room_seq, created_at FROM documents LIMIT 0",
        ] {
            sqlx::query(probe).fetch_optional(pool).await?;
        }
    }
    if schema_version >= 9 {
        sqlx::query(
            "SELECT chunk_rowid, chunk_id, document_id, room_id, scope, owner_principal_id, chunk_seq, page_or_row, char_start, char_end, text FROM document_chunks LIMIT 0",
        )
        .fetch_optional(pool)
        .await?;
        sqlx::query("SELECT text FROM document_chunks_fts LIMIT 0")
            .fetch_optional(pool)
            .await?;
        sqlx::query("SELECT sha256, enqueued_at FROM document_blob_gc_queue LIMIT 0")
            .fetch_optional(pool)
            .await?;
    }
    if schema_version >= 10 {
        for probe in [
            "SELECT thesis_id, room_id, author_principal_id, ticker, topic, stance, reference_price_cents, reference_price_display, reference_price_currency, reference_as_of, thesis_summary, invalidation_trigger, target_review_at, review_status, reviewed_at, outcome_note, linked_brief_id, linked_artifact_id, revision, created_at, updated_at FROM thesis_entries LIMIT 0",
            "SELECT room_id, principal_id, operation, idempotency_key, request_sha256, response_json, created_at FROM thesis_idempotency LIMIT 0",
        ] {
            sqlx::query(probe).fetch_optional(pool).await?;
        }
    }
    if schema_version >= 11 {
        for probe in [
            "SELECT brief_id, room_id, version, supersedes_brief_id, title, subject_tickers_json, compiled_by_principal_id, room_visibility, redaction_mode, verdict, stance_label, bull_case_json, dissent_bear_case_json, key_numbers_json, cited_sources_json, open_risks_json, disclaimers_json, source_watermark_seq, compiled_at FROM compiled_briefs LIMIT 0",
            "SELECT room_id, principal_id, idempotency_key, request_sha256, response_json, created_at FROM compiled_brief_idempotency LIMIT 0",
        ] {
            sqlx::query(probe).fetch_optional(pool).await?;
        }
    }
    if schema_version >= 12 {
        for probe in [
            "SELECT room_id, enabled, default_policy, timezone, quiet_hours_start, quiet_hours_end, watched_tickers_json, include_portfolio_tickers, lead_time_hours, daily_budget_guard_enabled, paid_spend_allowed, last_run_status, last_run_at, last_catalyst_id, last_deferred_reason, revision, updated_at FROM room_catalyst_heartbeats LIMIT 0",
            "SELECT room_id, bot_id, catalyst_id, dedupe_key, status, defer_reason, published_contribution_id, attempt_count, first_seen_at, last_evaluated_at, completed_at FROM catalyst_heartbeat_runs LIMIT 0",
            "SELECT room_id, principal_id, idempotency_key, request_sha256, response_json, created_at FROM room_catalyst_heartbeat_idempotency LIMIT 0",
        ] {
            sqlx::query(probe).fetch_optional(pool).await?;
        }
    }
    Ok(())
}

async fn validate_schema_object_definitions(
    pool: &SqlitePool,
    schema_version: u32,
    include_v2_versioned: bool,
) -> Result<(), sqlx::Error> {
    let expected =
        canonical_application_schema_objects(schema_version, include_v2_versioned).await?;
    let actual = application_schema_objects(pool).await?;
    if expected == &actual {
        Ok(())
    } else {
        Err(incompatible_schema())
    }
}

async fn canonical_application_schema_objects(
    schema_version: u32,
    include_v2_versioned: bool,
) -> Result<&'static Vec<(String, String, String, String)>, sqlx::Error> {
    let cell = match (schema_version, include_v2_versioned) {
        (1, _) => &CANONICAL_V1,
        (2, false) => &CANONICAL_V2_LEGACY,
        (2, true) => &CANONICAL_V2_VERSIONED,
        (3, _) => &CANONICAL_V3,
        (4, _) => &CANONICAL_V4,
        (5, _) => &CANONICAL_V5,
        (6, _) => &CANONICAL_V6,
        (7, _) => &CANONICAL_V7,
        (8, _) => &CANONICAL_V8,
        (9, _) => &CANONICAL_V9,
        (10, _) => &CANONICAL_V10,
        (11, _) => &CANONICAL_V11,
        (12, _) => &CANONICAL_V12,
        _ => return Err(incompatible_schema()),
    };
    cell.get_or_try_init(|| async move {
        let canonical = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await?;
        for migration in MIGRATOR
            .iter()
            .filter(|migration| migration.version <= i64::from(schema_version))
        {
            sqlx::raw_sql(migration.sql.as_ref())
                .execute(&canonical)
                .await?;
            if migration.version == 2 && include_v2_versioned {
                sqlx::raw_sql(crate::migrations::VERSIONED_MIGRATION)
                    .execute(&canonical)
                    .await?;
            }
        }
        let objects = application_schema_objects(&canonical).await?;
        canonical.close().await;
        Ok(objects)
    })
    .await
}

async fn application_schema_objects(
    pool: &SqlitePool,
) -> Result<Vec<(String, String, String, String)>, sqlx::Error> {
    let objects: Vec<(String, String, String, String)> = sqlx::query_as(
        "SELECT type, name, tbl_name, COALESCE(sql, '') \
         FROM sqlite_schema \
         WHERE name NOT LIKE 'sqlite_%' \
           AND name <> '_sqlx_migrations' \
           AND tbl_name <> '_sqlx_migrations' \
         ORDER BY type, name, tbl_name",
    )
    .fetch_all(pool)
    .await?;
    Ok(objects
        .into_iter()
        .map(|(object_type, name, table, sql)| {
            (object_type, name, table, normalize_schema_sql(sql))
        })
        .collect())
}

fn normalize_schema_sql(sql: String) -> String {
    let mut normalized = String::with_capacity(sql.len());
    let mut characters = sql.chars().peekable();
    let mut quote = None;
    let mut pending_space = false;

    while let Some(character) = characters.next() {
        if let Some(delimiter) = quote {
            normalized.push(character);
            if character == delimiter {
                if characters.peek() == Some(&delimiter) {
                    normalized.push(characters.next().expect("peeked quote"));
                } else {
                    quote = None;
                }
            }
            continue;
        }

        match character {
            '\'' | '"' => {
                if pending_space && !normalized.is_empty() && !normalized.ends_with('(') {
                    normalized.push(' ');
                }
                pending_space = false;
                quote = Some(character);
                normalized.push(character);
            }
            character if character.is_whitespace() => pending_space = true,
            '(' | ')' | ',' => {
                if normalized.ends_with(' ') {
                    normalized.pop();
                }
                normalized.push(character);
                pending_space = false;
            }
            _ => {
                if pending_space && !normalized.is_empty() && !normalized.ends_with('(') {
                    normalized.push(' ');
                }
                pending_space = false;
                normalized.push(character);
            }
        }
    }

    normalized
}

async fn validate_migration_ledger_definition(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    let expected = CANONICAL_LEDGER
        .get_or_try_init(|| async {
            let canonical = SqlitePoolOptions::new()
                .max_connections(1)
                .connect("sqlite::memory:")
                .await?;
            sqlx::raw_sql(MIGRATION_LEDGER_SQL)
                .execute(&canonical)
                .await?;
            let objects = ledger_schema_objects(&canonical).await?;
            canonical.close().await;
            Ok::<_, sqlx::Error>(objects)
        })
        .await?;
    let actual = ledger_schema_objects(pool).await?;
    if expected == &actual {
        Ok(())
    } else {
        Err(incompatible_schema())
    }
}

async fn ledger_schema_objects(
    pool: &SqlitePool,
) -> Result<Vec<(String, String, String, String)>, sqlx::Error> {
    let objects: Vec<(String, String, String, String)> = sqlx::query_as(
        "SELECT type, name, tbl_name, COALESCE(sql, '') \
         FROM sqlite_schema \
         WHERE name = '_sqlx_migrations' OR tbl_name = '_sqlx_migrations' \
         ORDER BY type, name, tbl_name",
    )
    .fetch_all(pool)
    .await?;
    Ok(objects
        .into_iter()
        .map(|(object_type, name, table, sql)| {
            (object_type, name, table, normalize_schema_sql(sql))
        })
        .collect())
}

async fn migration_ledger_version(pool: &SqlitePool) -> Result<i64, sqlx::Error> {
    let version: Option<i64> = sqlx::query_scalar("SELECT MAX(version) FROM _sqlx_migrations")
        .fetch_one(pool)
        .await?;
    let version = version.ok_or_else(incompatible_schema)?;
    if version < 1 || version > i64::from(crate::STORE_SCHEMA_VERSION) {
        return Err(incompatible_schema());
    }
    Ok(version)
}

async fn validate_migration_ledger(
    pool: &SqlitePool,
    schema_version: i64,
) -> Result<(), sqlx::Error> {
    validate_migration_ledger_definition(pool).await?;
    let columns: Vec<String> =
        sqlx::query_scalar("SELECT name FROM pragma_table_info('_sqlx_migrations') ORDER BY cid")
            .fetch_all(pool)
            .await?;
    let expected_columns = [
        "version",
        "description",
        "installed_on",
        "success",
        "checksum",
        "execution_time",
    ];
    if columns.len() != expected_columns.len()
        || !columns
            .iter()
            .zip(expected_columns.iter())
            .all(|(actual, expected)| actual.as_str() == *expected)
    {
        return Err(incompatible_schema());
    }

    let rows: Vec<(i64, String, i64, Vec<u8>)> = sqlx::query_as(
        "SELECT version, description, success, checksum \
         FROM _sqlx_migrations ORDER BY version",
    )
    .fetch_all(pool)
    .await?;
    let expected: Vec<_> = MIGRATOR
        .iter()
        .filter(|migration| migration.version <= schema_version)
        .collect();
    if rows.len() != expected.len() {
        return Err(incompatible_schema());
    }
    for (row, migration) in rows.iter().zip(expected.iter()) {
        if row.0 != migration.version
            || row.1 != migration.description.as_ref()
            || row.2 != 1
            || row.3.as_slice() != migration.checksum.as_ref()
        {
            return Err(incompatible_schema());
        }
    }
    Ok(())
}

async fn has_schema_object(
    pool: &SqlitePool,
    object_type: &str,
    name: &str,
) -> Result<bool, sqlx::Error> {
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_schema WHERE type = ? AND name = ?")
            .bind(object_type)
            .bind(name)
            .fetch_one(pool)
            .await?;
    Ok(count == 1)
}

async fn require_schema_object(
    pool: &SqlitePool,
    object_type: &str,
    name: &str,
    table: &str,
) -> Result<(), sqlx::Error> {
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_schema WHERE type = ? AND name = ? AND tbl_name = ?",
    )
    .bind(object_type)
    .bind(name)
    .bind(table)
    .fetch_one(pool)
    .await?;
    if count == 1 {
        Ok(())
    } else {
        Err(incompatible_schema())
    }
}

async fn validate_room_scope_unique_index(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    let indexes: Vec<(i64, String, i64, String, i64)> =
        sqlx::query_as("PRAGMA index_list('resources')")
            .fetch_all(pool)
            .await?;
    let unique = indexes.iter().any(|(_, name, unique, _, partial)| {
        name == "resources_id_room_scope_idx" && *unique == 1 && *partial == 0
    });
    let columns: Vec<(i64, i64, String)> =
        sqlx::query_as("PRAGMA index_info('resources_id_room_scope_idx')")
            .fetch_all(pool)
            .await?;
    let expected_columns = columns.len() == 2 && columns[0].2 == "id" && columns[1].2 == "room_id";
    if unique && expected_columns {
        Ok(())
    } else {
        Err(incompatible_schema())
    }
}

fn incompatible_schema() -> sqlx::Error {
    sqlx::Error::Protocol("local store schema is partial or incompatible".to_owned())
}

#[cfg(all(test, unix))]
#[test]
fn dropping_workspace_ownership_releases_the_lock_even_with_an_inherited_descriptor() {
    let directory = create_private_inspection_directory().unwrap();
    let store = directory.join("desk.sqlite3");
    let owner = acquire_local_ownership(&store).unwrap();
    // A child between fork and exec still holds the same open file description.
    let inherited = owner.file.try_clone().unwrap();
    assert!(matches!(
        acquire_local_ownership(&store),
        Err(StoreOwnershipError::AlreadyOwned)
    ));
    drop(owner);
    let next = acquire_local_ownership(&store);
    drop(inherited);
    drop(next.expect("the previous owner has released the workspace"));
    std::fs::remove_dir_all(directory).unwrap();
}
