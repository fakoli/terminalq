//! Schema, migration, invariant, durable runtime SSE event and tamper-detection
//! tests for v5 consolidated runtime schema (`terminalq-03-runtime:T303`,
//! R001, R005, R012, R013).

#![forbid(unsafe_code)]

use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::{EventId, IdempotencyKey};
use terminalq_domain::room::{ResourceId, RoomId};
use terminalq_store::STORE_SCHEMA_VERSION;
use terminalq_store::events::{
    EventStore, EventStoreError, RUNTIME_DURABLE_EVENT_TYPES, ReplayCursor, ReplayDecision,
    ReplayLimits, ReplayPageDecision,
};
use terminalq_store::idempotency::RequestFingerprint;
use terminalq_store::migrations::{self, MigrationError};
use terminalq_store::startup;
use terminalq_store::tx::{AtomicMutationStore, CreateResourceMutation, MutationError, NewEvent};

const INITIAL_MIGRATION_SQL: &str = include_str!("../migrations/0001_initial.sql");
const PREFERENCES_MIGRATION_SQL: &str = include_str!("../migrations/0002_preferences.sql");
const VERSIONED_MIGRATION_SQL: &str = include_str!("../schema/0002_versioned_migrations.sql");
const DISPATCH_MIGRATION_SQL: &str = include_str!("../migrations/0003_event_dispatch_cursors.sql");
const ROOMS_MIGRATION_SQL: &str = include_str!("../migrations/0004_rooms_multi_bot.sql");
const RUNTIME_MIGRATION_SQL: &str = include_str!("../migrations/0005_runtime_schema.sql");

const SAMPLE_DIGEST_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SAMPLE_DIGEST_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const SAMPLE_DIGEST_C: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";

static NEXT_DIR: AtomicU64 = AtomicU64::new(1);

struct TestDir(PathBuf);

impl TestDir {
    fn new(label: &str) -> Self {
        let seq = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "terminalq-runtime-schema-{label}-{}-{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create test scratch dir");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn connect(path: &Path, create: bool) -> sqlx::SqlitePool {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(create)
        .foreign_keys(true);
    SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .expect("connect sqlite test database")
}

async fn seed_v4_store_via_migrations(path: &Path) -> Vec<(i64, String, Vec<u8>)> {
    let pool = connect(path, true).await;
    for sql in [
        INITIAL_MIGRATION_SQL,
        PREFERENCES_MIGRATION_SQL,
        VERSIONED_MIGRATION_SQL,
        DISPATCH_MIGRATION_SQL,
        ROOMS_MIGRATION_SQL,
    ] {
        sqlx::raw_sql(sql)
            .execute(&pool)
            .await
            .expect("apply v1-v4 migration");
    }

    let ledgers = vec![
        (
            1_i64,
            "initial".to_owned(),
            Sha256::digest(INITIAL_MIGRATION_SQL.as_bytes()).to_vec(),
        ),
        (
            2_i64,
            "versioned_migrations".to_owned(),
            Sha256::digest(VERSIONED_MIGRATION_SQL.as_bytes()).to_vec(),
        ),
        (
            3_i64,
            "event_dispatch_cursors".to_owned(),
            Sha256::digest(DISPATCH_MIGRATION_SQL.as_bytes()).to_vec(),
        ),
        (
            4_i64,
            "rooms_multi_bot".to_owned(),
            Sha256::digest(ROOMS_MIGRATION_SQL.as_bytes()).to_vec(),
        ),
    ];
    for (version, name, checksum) in &ledgers {
        sqlx::query(
            "INSERT INTO terminalq_schema_migrations (version, name, checksum) VALUES (?, ?, ?)",
        )
        .bind(version)
        .bind(name)
        .bind(checksum.as_slice())
        .execute(&pool)
        .await
        .expect("seed v1-v4 ledger");
    }

    sqlx::raw_sql(
        "INSERT INTO principals (id, kind, display_name, created_at) VALUES
             ('prn_owner', 'human', 'Desk Owner', '2026-01-10T09:00:00Z'),
             ('prn_collab', 'human', 'Reviewer', '2026-01-10T09:00:00Z'),
             ('bot_quill', 'bot', 'Quill', '2026-01-10T09:00:00Z');
         INSERT INTO rooms (id, owner_principal_id, title, created_at) VALUES
             ('room_night_wire', 'prn_owner', 'Night Wire', '2026-01-10T09:00:00Z'),
             ('room_general', 'prn_owner', 'General Desk', '2026-01-10T09:05:00Z');
         INSERT INTO room_members (room_id, principal_id, role) VALUES
             ('room_night_wire', 'prn_collab', 'member'),
             ('room_night_wire', 'bot_quill', 'member');
         INSERT INTO resources (id, owner_principal_id, room_id, created_at) VALUES
             ('res_brief_1', NULL, 'room_night_wire', '2026-01-10T09:01:00Z');
         INSERT INTO room_mutation_heads (room_id, revision, last_event_sequence) VALUES
             ('room_night_wire', 2, 1);
         INSERT INTO resource_states (resource_id, room_id, revision, state_json, updated_at) VALUES
             ('res_brief_1', 'room_night_wire', 2, '{\"status\":\"filed\"}', '2026-01-10T09:02:00Z');
         INSERT INTO durable_events (
             event_id, room_id, room_sequence, event_type, entity_id, entity_revision,
             cause_kind, actor_principal_id, occurred_at, payload_json
         ) VALUES (
             'evt_seed.0001', 'room_night_wire', 1, 'submission.filing', 'res_brief_1', 1,
             'submission', 'prn_owner', '2026-01-10T09:01:00Z',
             '{\"submission_id\":\"res_brief_1\",\"step_id\":\"step_1\",\"label\":\"Filing\",\"status\":\"active\"}'
         );
         INSERT INTO user_preferences (principal_id, last_selected_room_id, revision, updated_at) VALUES
             ('prn_owner', 'room_night_wire', 2, '2026-01-10T09:03:00Z');
         INSERT INTO event_dispatch_cursors (room_id, last_dispatched_sequence) VALUES
             ('room_night_wire', 1);
         INSERT INTO room_messages (
             contribution_id, room_id, room_seq, message_order, revision,
             author_principal_id, contribution_kind, title, body, summary,
             status, addressing_mode, audience_json, addressed_principal_ids_json, created_at
         ) VALUES (
             'msg_v4_1', 'room_night_wire', 1, 1, 1,
             'prn_owner', 'message', 'Opening', 'Check exposure', 'Check exposure',
             'filed', 'explicit_selection', '[]', '[\"bot_quill\"]', '2026-01-10T09:01:00Z'
         );
         INSERT INTO room_pins (
             pin_id, room_id, scope, owner_principal_id, target_kind, target_id,
             target_seq, revision, label, created_by_principal_id, created_at
         ) VALUES (
             'pin_v4_1', 'room_night_wire', 'room', NULL, 'contribution', 'msg_v4_1',
             1, 1, 'Pinned Opening', 'prn_owner', '2026-01-10T09:02:00Z'
         );",
    )
    .execute(&pool)
    .await
    .expect("seed v4 foundation and rooms rows");

    sqlx::query("PRAGMA user_version = 4")
        .execute(&pool)
        .await
        .expect("set user_version = 4");

    assert_eq!(
        migrations::inspect(&pool)
            .await
            .expect("v4 store must inspect cleanly")
            .version,
        4
    );
    pool.close().await;
    ledgers
}

async fn seed_runtime_fixtures(pool: &sqlx::SqlitePool) {
    sqlx::raw_sql(
        "INSERT INTO principals (id, kind, display_name, created_at) VALUES
             ('prn_owner', 'human', 'Owner Human', '2026-01-10T09:00:00Z'),
             ('prn_member', 'human', 'Member Human', '2026-01-10T09:00:00Z'),
             ('bot_quill', 'bot', 'Quill Analyst', '2026-01-10T09:00:00Z'),
             ('bot_vigil', 'bot', 'Vigil Risk', '2026-01-10T09:00:00Z');
         INSERT INTO rooms (id, owner_principal_id, title, created_at) VALUES
             ('room_alpha', 'prn_owner', 'Alpha Room', '2026-01-10T09:00:00Z'),
             ('room_beta', 'prn_owner', 'Beta Room', '2026-01-10T09:00:00Z');
         INSERT INTO room_members (room_id, principal_id, role) VALUES
             ('room_alpha', 'prn_member', 'member'),
             ('room_alpha', 'bot_quill', 'member'),
             ('room_alpha', 'bot_vigil', 'member');",
    )
    .execute(pool)
    .await
    .expect("seed principals and rooms");

    sqlx::query(
        "INSERT INTO bots (
             bot_id, principal_id, operator_principal_id, status, current_version, revision,
             created_at, updated_at, disabled_at
         ) VALUES (
             'bot_quill', 'bot_quill', 'prn_owner', 'active', 1, 1,
             '2026-01-10T09:00:00Z', '2026-01-10T09:00:00Z', NULL
         )",
    )
    .execute(pool)
    .await
    .expect("seed bot");

    sqlx::query(
        "INSERT INTO bot_versions (
             bot_id, version, operator_principal_id, display_name, role,
             instructions, instructions_summary, instructions_digest,
             harness_id, model_provider_alias, model_id,
             declared_capabilities_json, required_tools_json, supported_output_types_json,
             processing_policy_json, default_destination_kind, paid_api_disabled_in_v1, created_at
         ) VALUES (
             'bot_quill', 1, 'prn_owner', 'Quill Analyst', 'Macro specialist',
             'Inspect authorized documents and cite evidence.', 'Cites authorized evidence', ?,
             'synthetic', 'local_anvil', 'synthetic-desk-v1',
             '[\"read_room_context\",\"read_documents\",\"publish_contribution\"]',
             '[\"document_retrieve\"]',
             '[\"contribution\",\"evidence_summary\"]',
             '{\"default_destination\":{\"kind\":\"local\",\"endpoint_id\":\"local_anvil\"},\"allowed_local_endpoints\":[\"local_anvil\"],\"selected_external_destinations\":[],\"paid_api_opt_in\":false,\"paid_api_disabled_in_v1\":true}',
             'local', 1, '2026-01-10T09:00:00Z'
         )",
    )
    .bind(SAMPLE_DIGEST_A)
    .execute(pool)
    .await
    .expect("seed bot version 1");

    sqlx::query(
        "INSERT INTO tool_manifests (
             tool_id, version, revision, status, display_name, description, effect_class,
             required_scopes_json, service_dependencies_json, allowed_destinations_json,
             approval_required, input_schema_digest, output_schema_digest,
             input_schema_summary, output_schema_summary, resource_limits_json,
             container_isolation_required, approved_by_principal_id,
             created_at, updated_at, disabled_at
         ) VALUES (
             'portfolio_inspect', '1.0.0', 1, 'enabled', 'Portfolio Inspect',
             'Read-only portfolio holdings inspection', 'read_only',
             '[\"portfolio.read\"]', '[\"portfolio\"]', '[\"local_anvil\"]',
             1, ?, ?,
             'account_id: string', 'holdings: array',
             '{\"max_cpu_millis\":1000,\"max_memory_mib\":256,\"max_pids\":32,\"timeout_ms\":15000,\"max_output_bytes\":65536,\"network_egress\":\"none\",\"read_only_root_fs\":true}',
             1, 'prn_owner',
             '2026-01-10T09:00:00Z', '2026-01-10T09:00:00Z', NULL
         )",
    )
    .bind(SAMPLE_DIGEST_A)
    .bind(SAMPLE_DIGEST_B)
    .execute(pool)
    .await
    .expect("seed tool manifest");

    sqlx::query(
        "INSERT INTO bot_runs (
             run_id, turn_id, room_id, bot_id, bot_version, bot_principal_id,
             initiating_principal_id, parent_run_id, root_run_id, status, revision,
             execution_generation, execution_mode, selected_harness_id, actual_harness_id,
             selected_model_id, actual_model_id, destination_kind, destination_json,
             policy_revision, remaining_time_ms, remaining_tokens, remaining_tool_calls,
             remaining_handoffs, elapsed_ms, tokens_used, tool_calls_used,
             has_uncertain_external_effect, completion_outcome, context_receipt_json,
             contribution_id, failure_code, failure_detail,
             started_at, completed_at, created_at, updated_at
         ) VALUES (
             'run_root_1', 'turn_1', 'room_alpha', 'bot_quill', 1, 'bot_quill',
             'prn_owner', NULL, 'run_root_1', 'running', 2,
             1, 'synthetic', 'synthetic', 'synthetic',
             'synthetic-desk-v1', 'synthetic-desk-v1', 'local',
             '{\"kind\":\"local\",\"endpoint_id\":\"local_anvil\"}',
             1, 60000, 16000, 8, 2, 100, 250, 0,
             0, NULL, NULL, NULL, NULL, NULL,
             '2026-01-10T09:01:00Z', NULL, '2026-01-10T09:00:50Z', '2026-01-10T09:01:00Z'
         )",
    )
    .execute(pool)
    .await
    .expect("seed active root bot run");

    sqlx::query(
        "INSERT INTO tool_calls (
             tool_call_id, run_id, turn_id, room_id, bot_id, bot_version,
             tool_id, tool_version, status, revision, execution_generation, execution_mode,
             canonical_args_digest, safe_input_summary, outcome_summary, approval_id,
             evidence_ids_json, calculation_lineage_json, isolation_json,
             tokens_used, duration_ms, estimated_cost_micros, currency, quota_bucket,
             post_revocation_redacted, warnings_json, requested_at, started_at, completed_at
         ) VALUES (
             'tc_1', 'run_root_1', 'turn_1', 'room_alpha', 'bot_quill', 1,
             'portfolio_inspect', '1.0.0', 'awaiting_approval', 1, 1, 'synthetic',
             ?, 'Inspect primary holdings summary', NULL, NULL,
             '[]', NULL,
             '{\"backend\":\"synthetic\",\"network_egress\":\"none\",\"read_only_root_fs\":true}',
             0, 0, 0, 'USD', NULL, 0, '[]',
             '2026-01-10T09:01:05Z', NULL, NULL
         )",
    )
    .bind(SAMPLE_DIGEST_C)
    .execute(pool)
    .await
    .expect("seed tool call");
}

#[tokio::test]
async fn fresh_store_and_v4_upgrade_install_v5_runtime_schema_preserving_rows_and_checksums() {
    const {
        assert!(STORE_SCHEMA_VERSION >= 5);
    }
    assert_eq!(
        RUNTIME_DURABLE_EVENT_TYPES,
        &[
            "botrun.status",
            "toolcall.status",
            "approval.requested",
            "approval.resolved",
        ]
    );

    let dir = TestDir::new("upgrade");

    // 1. Fresh store via migrations::migrate advances 0 -> STORE_SCHEMA_VERSION cleanly.
    let fresh_path = dir.path().join("fresh.sqlite3");
    let fresh_pool = connect(&fresh_path, true).await;
    let fresh_report = migrations::migrate(&fresh_pool)
        .await
        .expect("migrate fresh store to current schema");
    assert_eq!(fresh_report.from_version, 0);
    assert_eq!(fresh_report.to_version, STORE_SCHEMA_VERSION);
    assert_eq!(
        fresh_report.applied_versions,
        (1..=STORE_SCHEMA_VERSION).collect::<Vec<_>>()
    );
    let repeat = migrations::migrate(&fresh_pool)
        .await
        .expect("repeat migration must be idempotent");
    assert_eq!(repeat.from_version, STORE_SCHEMA_VERSION);
    assert_eq!(repeat.to_version, STORE_SCHEMA_VERSION);
    assert!(repeat.applied_versions.is_empty());
    fresh_pool.close().await;

    // 2. Fresh store via startup::open_local initializes current schema + both migration ledgers.
    let startup_path = dir.path().join("startup-fresh.sqlite3");
    let startup_pool = startup::open_local(&startup_path, true)
        .await
        .expect("startup::open_local on fresh store");
    let sqlx_versions: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&startup_pool)
            .await
            .expect("read _sqlx_migrations");
    assert_eq!(
        sqlx_versions,
        (1..=i64::from(STORE_SCHEMA_VERSION)).collect::<Vec<_>>()
    );
    assert_eq!(
        migrations::inspect(&startup_pool)
            .await
            .expect("inspect fresh store")
            .version,
        STORE_SCHEMA_VERSION
    );
    startup_pool.close().await;

    // 3. Supported v4 -> current upgrade via migrations::migrate preserves foundation + rooms rows & v1-v4 checksums.
    let v4_path = dir.path().join("upgrade-v4.sqlite3");
    let expected_v1_to_v4 = seed_v4_store_via_migrations(&v4_path).await;

    let v4_pool = connect(&v4_path, false).await;
    let upgrade = migrations::migrate(&v4_pool)
        .await
        .expect("upgrade v4 store to current schema");
    assert_eq!(upgrade.from_version, 4);
    assert_eq!(upgrade.to_version, STORE_SCHEMA_VERSION);
    assert_eq!(
        upgrade.applied_versions,
        (5..=STORE_SCHEMA_VERSION).collect::<Vec<_>>()
    );
    assert_eq!(
        migrations::inspect(&v4_pool)
            .await
            .expect("inspect upgraded store")
            .version,
        STORE_SCHEMA_VERSION
    );

    let ledger_rows: Vec<(i64, String, Vec<u8>)> = sqlx::query_as(
        "SELECT version, name, checksum FROM terminalq_schema_migrations ORDER BY version",
    )
    .fetch_all(&v4_pool)
    .await
    .expect("read migration ledger after v4 upgrade");
    assert_eq!(ledger_rows.len(), STORE_SCHEMA_VERSION as usize);
    assert_eq!(&ledger_rows[..4], expected_v1_to_v4.as_slice());
    assert_eq!(ledger_rows[4].0, 5);
    assert_eq!(ledger_rows[4].1, "runtime_schema");
    assert_eq!(
        ledger_rows[4].2,
        Sha256::digest(RUNTIME_MIGRATION_SQL.as_bytes()).to_vec()
    );

    // Existing foundation and v4 rooms rows survive intact.
    let preserved_event: String =
        sqlx::query_scalar("SELECT event_id FROM durable_events WHERE room_id = 'room_night_wire'")
            .fetch_one(&v4_pool)
            .await
            .expect("preserved durable event");
    assert_eq!(preserved_event, "evt_seed.0001");
    let preserved_msg: String =
        sqlx::query_scalar("SELECT body FROM room_messages WHERE contribution_id = 'msg_v4_1'")
            .fetch_one(&v4_pool)
            .await
            .expect("preserved v4 room message");
    assert_eq!(preserved_msg, "Check exposure");
    let preserved_pin: String =
        sqlx::query_scalar("SELECT label FROM room_pins WHERE pin_id = 'pin_v4_1'")
            .fetch_one(&v4_pool)
            .await
            .expect("preserved v4 room pin");
    assert_eq!(preserved_pin, "Pinned Opening");

    startup::ensure_managed_store_ready(&v4_pool, false)
        .await
        .expect("startup validation accepts migrated v5 store");
    v4_pool.close().await;

    // 4. Managed v4 store (with _sqlx_migrations 1..=4) upgrades cleanly via startup::open_local.
    let ref_path = dir.path().join("sqlx-ref.sqlite3");
    let ref_pool = startup::open_local(&ref_path, false)
        .await
        .expect("create reference store for v1-v4 sqlx checksums");
    let sqlx_v1_v4: Vec<(i64, String, Vec<u8>)> = sqlx::query_as(
        "SELECT version, description, checksum FROM _sqlx_migrations WHERE version <= 4 ORDER BY version",
    )
    .fetch_all(&ref_pool)
    .await
    .expect("read v1-v4 sqlx checksums");
    ref_pool.close().await;

    let managed_v4_path = dir.path().join("managed-v4.sqlite3");
    let _ = seed_v4_store_via_migrations(&managed_v4_path).await;
    let managed_v4_pool = connect(&managed_v4_path, false).await;
    sqlx::raw_sql(
        "CREATE TABLE _sqlx_migrations (
             version BIGINT PRIMARY KEY,
             description TEXT NOT NULL,
             installed_on TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
             success BOOLEAN NOT NULL,
             checksum BLOB NOT NULL,
             execution_time BIGINT NOT NULL
         );",
    )
    .execute(&managed_v4_pool)
    .await
    .expect("create _sqlx_migrations on v4 store");
    for (version, description, checksum) in sqlx_v1_v4 {
        sqlx::query(
            "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time)
             VALUES (?, ?, TRUE, ?, 0)",
        )
        .bind(version)
        .bind(description)
        .bind(checksum)
        .execute(&managed_v4_pool)
        .await
        .expect("insert v1-v4 sqlx ledger row");
    }
    managed_v4_pool.close().await;

    let opened_v5 = startup::open_local(&managed_v4_path, false)
        .await
        .expect("startup::open_local upgrades managed v4 -> v5");
    let user_version: i64 = sqlx::query_scalar("PRAGMA user_version")
        .fetch_one(&opened_v5)
        .await
        .expect("read user_version");
    assert_eq!(user_version, i64::from(STORE_SCHEMA_VERSION));
    let preserved_room_title: String =
        sqlx::query_scalar("SELECT title FROM rooms WHERE id = 'room_general'")
            .fetch_one(&opened_v5)
            .await
            .expect("read preserved room");
    assert_eq!(preserved_room_title, "General Desk");
    opened_v5.close().await;
}

#[tokio::test]
async fn database_invariants_reject_bot_version_overwrites_negative_budgets_standing_approvals_and_bot_authorizers()
 {
    let dir = TestDir::new("invariants");
    let path = dir.path().join("invariants.sqlite3");
    let pool = startup::open_local(&path, false)
        .await
        .expect("open fresh v5 store");
    seed_runtime_fixtures(&pool).await;

    // 1. Historical bot versions cannot be updated, deleted, or replaced.
    assert!(
        sqlx::query("UPDATE bot_versions SET role = 'Tampered Role' WHERE bot_id = 'bot_quill' AND version = 1")
            .execute(&pool)
            .await
            .is_err(),
        "in-place UPDATE of historical bot_versions must fail closed"
    );
    assert!(
        sqlx::query("DELETE FROM bot_versions WHERE bot_id = 'bot_quill' AND version = 1")
            .execute(&pool)
            .await
            .is_err(),
        "DELETE of historical bot_versions must fail closed"
    );
    let replace_bv_err = sqlx::query(
        "INSERT OR REPLACE INTO bot_versions (
             bot_id, version, operator_principal_id, display_name, role,
             instructions, instructions_summary, instructions_digest,
             harness_id, model_provider_alias, model_id,
             declared_capabilities_json, required_tools_json, supported_output_types_json,
             processing_policy_json, default_destination_kind, paid_api_disabled_in_v1, created_at
         ) VALUES (
             'bot_quill', 1, 'prn_owner', 'Quill', 'Replaced',
             'Tampered', 'Tampered', ?,
             'synthetic', 'local_anvil', 'synthetic-desk-v1',
             '[]', '[]', '[\"contribution\"]', '{}', 'local', 1, '2026-01-10T09:05:00Z'
         )",
    )
    .bind(SAMPLE_DIGEST_B)
    .execute(&pool)
    .await
    .expect_err("INSERT OR REPLACE on existing bot_versions must fail closed");
    assert!(
        replace_bv_err.to_string().contains("cannot be replaced"),
        "bot_versions_no_replace_insert trigger must fire, got: {replace_bv_err}"
    );

    // Pointing bots.current_version to an uncreated version fails closed;
    // inserting version 2 then advancing current_version succeeds.
    assert!(
        sqlx::query("UPDATE bots SET current_version = 2, revision = 2 WHERE bot_id = 'bot_quill'")
            .execute(&pool)
            .await
            .is_err(),
        "advancing current_version without a persisted bot_versions row must fail closed"
    );
    sqlx::query(
        "INSERT INTO bot_versions (
             bot_id, version, operator_principal_id, display_name, role,
             instructions, instructions_summary, instructions_digest,
             harness_id, model_provider_alias, model_id,
             declared_capabilities_json, required_tools_json, supported_output_types_json,
             processing_policy_json, default_destination_kind, paid_api_disabled_in_v1, created_at
         ) VALUES (
             'bot_quill', 2, 'prn_owner', 'Quill Analyst', 'Macro specialist v2',
             'Inspect authorized docs and summarize.', 'Cites docs v2', ?,
             'local_anvil', 'local_anvil', 'local-model-v2',
             '[\"read_room_context\",\"read_documents\"]', '[\"document_retrieve\"]',
             '[\"contribution\"]', '{}', 'local', 1, '2026-01-10T09:10:00Z'
         )",
    )
    .bind(SAMPLE_DIGEST_B)
    .execute(&pool)
    .await
    .expect("inserting new immutable bot version 2 succeeds");
    sqlx::query("UPDATE bots SET current_version = 2, revision = 2, updated_at = '2026-01-10T09:10:00Z' WHERE bot_id = 'bot_quill'")
        .execute(&pool)
        .await
        .expect("advancing bots.current_version to 2 succeeds");

    // Bot principal cannot be bot operator or room grant authorizer; bots cannot be deleted.
    assert!(
        sqlx::query(
            "INSERT INTO bots (
                 bot_id, principal_id, operator_principal_id, status, current_version, revision,
                 created_at, updated_at, disabled_at
             ) VALUES (
                 'bot_vigil', 'bot_vigil', 'bot_quill', 'active', 1, 1,
                 '2026-01-10T09:00:00Z', '2026-01-10T09:00:00Z', NULL
             )",
        )
        .execute(&pool)
        .await
        .is_err(),
        "bot principal as operator must fail closed"
    );
    assert!(
        sqlx::query("DELETE FROM bots WHERE bot_id = 'bot_quill'")
            .execute(&pool)
            .await
            .is_err(),
        "deleting bots must fail closed"
    );
    assert!(
        sqlx::query(
            "INSERT INTO bot_room_grants (
                 room_id, bot_id, policy_revision, granted_capabilities_json, denied_capabilities_json,
                 allowed_tool_ids_json, effective_processing_policy_json,
                 personal_resource_access_granted, private_publish_permission_granted,
                 granted_by_principal_id, updated_at
             ) VALUES (
                 'room_alpha', 'bot_quill', 1, '[\"read_room_context\"]', '[\"read_documents\"]',
                 '[]', '{}', 0, 0, 'bot_vigil', '2026-01-10T09:05:00Z'
             )",
        )
        .execute(&pool)
        .await
        .is_err(),
        "bot principal granting room permissions must fail closed"
    );
    sqlx::query(
        "INSERT INTO bot_room_grants (
             room_id, bot_id, policy_revision, granted_capabilities_json, denied_capabilities_json,
             allowed_tool_ids_json, effective_processing_policy_json,
             personal_resource_access_granted, private_publish_permission_granted,
             granted_by_principal_id, updated_at
         ) VALUES (
             'room_alpha', 'bot_quill', 1, '[\"read_room_context\"]', '[\"read_documents\"]',
             '[]', '{}', 0, 0, 'prn_owner', '2026-01-10T09:05:00Z'
         )",
    )
    .execute(&pool)
    .await
    .expect("human owner granting narrowed room permissions succeeds");

    // 2. Negative run budgets, >120s time cap, budget expansion, illegal transitions and stale leases fail closed.
    for (label, sql) in [
        (
            "negative remaining_time_ms",
            "UPDATE bot_runs SET remaining_time_ms = -1 WHERE run_id = 'run_root_1'",
        ),
        (
            "remaining_time_ms above 120s cap",
            "UPDATE bot_runs SET remaining_time_ms = 120001 WHERE run_id = 'run_root_1'",
        ),
        (
            "negative remaining_tokens",
            "UPDATE bot_runs SET remaining_tokens = -5 WHERE run_id = 'run_root_1'",
        ),
        (
            "negative remaining_tool_calls",
            "UPDATE bot_runs SET remaining_tool_calls = -1 WHERE run_id = 'run_root_1'",
        ),
        (
            "negative remaining_handoffs",
            "UPDATE bot_runs SET remaining_handoffs = -1 WHERE run_id = 'run_root_1'",
        ),
        (
            "negative elapsed_ms",
            "UPDATE bot_runs SET elapsed_ms = -1 WHERE run_id = 'run_root_1'",
        ),
        (
            "negative tokens_used",
            "UPDATE bot_runs SET tokens_used = -10 WHERE run_id = 'run_root_1'",
        ),
        (
            "negative tool_calls_used",
            "UPDATE bot_runs SET tool_calls_used = -1 WHERE run_id = 'run_root_1'",
        ),
        (
            "expanding remaining_tokens on update",
            "UPDATE bot_runs SET remaining_tokens = 20000 WHERE run_id = 'run_root_1'",
        ),
        (
            "running back to queued",
            "UPDATE bot_runs SET status = 'queued', revision = 3 WHERE run_id = 'run_root_1'",
        ),
        (
            "cancelling without advancing execution_generation",
            "UPDATE bot_runs SET status = 'cancelled', revision = 3, completed_at = '2026-01-10T09:02:00Z' WHERE run_id = 'run_root_1'",
        ),
    ] {
        assert!(
            sqlx::query(sql).execute(&pool).await.is_err(),
            "bot_runs invariant must fail closed: {label}"
        );
    }

    // Lease must match current execution_generation of an active run.
    assert!(
        sqlx::query(
            "INSERT INTO bot_run_leases (run_id, room_id, lease_owner, execution_generation, acquired_at, heartbeat_at, expires_at)
             VALUES ('run_root_1', 'room_alpha', 'worker-a', 2, '2026-01-10T09:01:00Z', '2026-01-10T09:01:00Z', '2026-01-10T09:02:00Z')",
        )
        .execute(&pool)
        .await
        .is_err(),
        "lease with mismatched execution_generation must fail closed"
    );
    sqlx::query(
        "INSERT INTO bot_run_leases (run_id, room_id, lease_owner, execution_generation, acquired_at, heartbeat_at, expires_at)
         VALUES ('run_root_1', 'room_alpha', 'worker-a', 1, '2026-01-10T09:01:00Z', '2026-01-10T09:01:00Z', '2026-01-10T09:02:00Z')",
    )
    .execute(&pool)
    .await
    .expect("valid lease at generation 1 succeeds");

    // 3. Standing approvals (max_uses != 1) and bot authorizers on approvals fail closed.
    for (label, max_uses, owner_id, authorizer_id, status, decision, decided_at, dec_rev) in [
        (
            "standing approval max_uses = 2",
            2_i64,
            "prn_owner",
            None,
            "pending",
            None,
            None,
            None,
        ),
        (
            "zero-use approval max_uses = 0",
            0_i64,
            "prn_owner",
            None,
            "pending",
            None,
            None,
            None,
        ),
        (
            "bot principal as approval owner",
            1_i64,
            "bot_quill",
            None,
            "pending",
            None,
            None,
            None,
        ),
        (
            "bot principal as approval authorizer on INSERT",
            1_i64,
            "prn_owner",
            Some("bot_quill"),
            "approved",
            Some("approve"),
            Some("2026-01-10T09:01:30Z"),
            Some(1_i64),
        ),
    ] {
        assert!(
            sqlx::query(
                "INSERT INTO approvals (
                     approval_id, binding_ref, room_id, turn_id, run_id, tool_call_id,
                     requester_bot_id, requester_bot_version, requester_display_name,
                     owner_principal_id, acting_principal_id, tool_id, tool_version,
                     canonical_args_digest, target_resource_id, disclosure_audience_kind,
                     disclosure_principal_id, disclosure_room_id, destination_kind, destination_json,
                     policy_revision, max_uses, uses_consumed, purpose, action_summary,
                     affected_resource_summary, safe_input_summary, status, revision,
                     authorizer_principal_id, decision, decision_policy_revision, decision_note,
                     decided_at, expires_at, created_at, updated_at
                 ) VALUES (
                     'apr_bad', 'bind_bad', 'room_alpha', 'turn_1', 'run_root_1', 'tc_1',
                     'bot_quill', 1, 'Quill Analyst',
                     ?, 'prn_owner', 'portfolio_inspect', '1.0.0',
                     ?, 'res_portfolio_1', 'private_owner',
                     'prn_owner', NULL, 'local', '{\"kind\":\"local\",\"endpoint_id\":\"local_anvil\"}',
                     1, ?, 0, 'Inspect private holdings', 'Read portfolio holdings',
                     'Primary brokerage holdings', 'account_id=acct_1', ?, 1,
                     ?, ?, ?, NULL,
                     ?, '2026-01-10T09:15:00Z', '2026-01-10T09:01:10Z', '2026-01-10T09:01:10Z'
                 )",
            )
            .bind(owner_id)
            .bind(SAMPLE_DIGEST_C)
            .bind(max_uses)
            .bind(status)
            .bind(authorizer_id)
            .bind(decision)
            .bind(dec_rev)
            .bind(decided_at)
            .execute(&pool)
            .await
            .is_err(),
            "approval invariant must fail closed: {label}"
        );
    }

    // Valid single-use pending approval succeeds.
    sqlx::query(
        "INSERT INTO approvals (
             approval_id, binding_ref, room_id, turn_id, run_id, tool_call_id,
             requester_bot_id, requester_bot_version, requester_display_name,
             owner_principal_id, acting_principal_id, tool_id, tool_version,
             canonical_args_digest, target_resource_id, disclosure_audience_kind,
             disclosure_principal_id, disclosure_room_id, destination_kind, destination_json,
             policy_revision, max_uses, uses_consumed, purpose, action_summary,
             affected_resource_summary, safe_input_summary, status, revision,
             authorizer_principal_id, decision, decision_policy_revision, decision_note,
             decided_at, expires_at, created_at, updated_at
         ) VALUES (
             'apr_1', 'bind_1', 'room_alpha', 'turn_1', 'run_root_1', 'tc_1',
             'bot_quill', 1, 'Quill Analyst',
             'prn_owner', 'prn_owner', 'portfolio_inspect', '1.0.0',
             ?, 'res_portfolio_1', 'private_owner',
             'prn_owner', NULL, 'local', '{\"kind\":\"local\",\"endpoint_id\":\"local_anvil\"}',
             1, 1, 0, 'Inspect private holdings', 'Read portfolio holdings',
             'Primary brokerage holdings', 'account_id=acct_1', 'pending', 1,
             NULL, NULL, NULL, NULL,
             NULL, '2026-01-10T09:15:00Z', '2026-01-10T09:01:10Z', '2026-01-10T09:01:10Z'
         )",
    )
    .bind(SAMPLE_DIGEST_C)
    .execute(&pool)
    .await
    .expect("insert valid pending single-use approval");

    // Bot authorizer on UPDATE fails closed; NULL decision/decision_policy_revision fail closed (3VL guard);
    // stale policy_revision fails closed; mutating binding or review summary fields fails closed;
    // jumping pending -> consumed fails closed.
    for (label, sql) in [
        (
            "bot authorizer on UPDATE",
            "UPDATE approvals SET status = 'approved', revision = 2, authorizer_principal_id = 'bot_vigil', decision = 'approve', decision_policy_revision = 1, decided_at = '2026-01-10T09:02:00Z', updated_at = '2026-01-10T09:02:00Z' WHERE approval_id = 'apr_1'",
        ),
        (
            "non-owner human authorizer on UPDATE",
            "UPDATE approvals SET status = 'approved', revision = 2, authorizer_principal_id = 'prn_member', decision = 'approve', decision_policy_revision = 1, decided_at = '2026-01-10T09:02:00Z', updated_at = '2026-01-10T09:02:00Z' WHERE approval_id = 'apr_1'",
        ),
        (
            "NULL decision on approved UPDATE (3VL guard)",
            "UPDATE approvals SET status = 'approved', revision = 2, authorizer_principal_id = 'prn_owner', decision = NULL, decision_policy_revision = 1, decided_at = '2026-01-10T09:02:00Z', updated_at = '2026-01-10T09:02:00Z' WHERE approval_id = 'apr_1'",
        ),
        (
            "NULL decision_policy_revision on approved UPDATE (3VL guard)",
            "UPDATE approvals SET status = 'approved', revision = 2, authorizer_principal_id = 'prn_owner', decision = 'approve', decision_policy_revision = NULL, decided_at = '2026-01-10T09:02:00Z', updated_at = '2026-01-10T09:02:00Z' WHERE approval_id = 'apr_1'",
        ),
        (
            "NULL decision on denied UPDATE (3VL guard)",
            "UPDATE approvals SET status = 'denied', revision = 2, authorizer_principal_id = 'prn_owner', decision = NULL, decision_policy_revision = 1, decided_at = '2026-01-10T09:02:00Z', updated_at = '2026-01-10T09:02:00Z' WHERE approval_id = 'apr_1'",
        ),
        (
            "stale decision_policy_revision",
            "UPDATE approvals SET status = 'approved', revision = 2, authorizer_principal_id = 'prn_owner', decision = 'approve', decision_policy_revision = 2, decided_at = '2026-01-10T09:02:00Z', updated_at = '2026-01-10T09:02:00Z' WHERE approval_id = 'apr_1'",
        ),
        (
            "mutating canonical_args_digest",
            "UPDATE approvals SET canonical_args_digest = 'dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd' WHERE approval_id = 'apr_1'",
        ),
        (
            "mutating approval purpose summary",
            "UPDATE approvals SET purpose = 'Rewritten purpose' WHERE approval_id = 'apr_1'",
        ),
        (
            "mutating approval safe_input_summary",
            "UPDATE approvals SET safe_input_summary = 'Rewritten input' WHERE approval_id = 'apr_1'",
        ),
        (
            "jumping pending -> consumed",
            "UPDATE approvals SET status = 'consumed', uses_consumed = 1, revision = 2, authorizer_principal_id = 'prn_owner', decision = 'approve', decision_policy_revision = 1, decided_at = '2026-01-10T09:02:00Z', updated_at = '2026-01-10T09:02:00Z' WHERE approval_id = 'apr_1'",
        ),
    ] {
        assert!(
            sqlx::query(sql).execute(&pool).await.is_err(),
            "approval UPDATE invariant must fail closed: {label}"
        );
    }

    // Direct consumed INSERT, NULL decision/policy_revision INSERT (3VL), and mismatched disclosure binding fail closed.
    for (label, sql) in [
        (
            "direct consumed INSERT",
            "INSERT INTO approvals (
                 approval_id, binding_ref, room_id, turn_id, run_id, tool_call_id,
                 requester_bot_id, requester_bot_version, requester_display_name,
                 owner_principal_id, acting_principal_id, tool_id, tool_version,
                 canonical_args_digest, target_resource_id, disclosure_audience_kind,
                 disclosure_principal_id, disclosure_room_id, destination_kind, destination_json,
                 policy_revision, max_uses, uses_consumed, purpose, action_summary,
                 affected_resource_summary, safe_input_summary, status, revision,
                 authorizer_principal_id, decision, decision_policy_revision, decision_note,
                 decided_at, expires_at, created_at, updated_at
             ) VALUES (
                 'apr_direct_consumed', 'bind_direct_consumed', 'room_alpha', 'turn_1', 'run_root_1', 'tc_1',
                 'bot_quill', 1, 'Quill Analyst',
                 'prn_owner', 'prn_owner', 'portfolio_inspect', '1.0.0',
                 'cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc', 'res_portfolio_1', 'private_owner',
                 'prn_owner', NULL, 'local', '{\"kind\":\"local\",\"endpoint_id\":\"local_anvil\"}',
                 1, 1, 1, 'Inspect', 'Read', 'Holdings', 'acct_1', 'consumed', 1,
                 'prn_owner', 'approve', 1, NULL,
                 '2026-01-10T09:01:30Z', '2026-01-10T09:15:00Z', '2026-01-10T09:01:10Z', '2026-01-10T09:01:30Z'
             )",
        ),
        (
            "approved INSERT with NULL decision (3VL guard)",
            "INSERT INTO approvals (
                 approval_id, binding_ref, room_id, turn_id, run_id, tool_call_id,
                 requester_bot_id, requester_bot_version, requester_display_name,
                 owner_principal_id, acting_principal_id, tool_id, tool_version,
                 canonical_args_digest, target_resource_id, disclosure_audience_kind,
                 disclosure_principal_id, disclosure_room_id, destination_kind, destination_json,
                 policy_revision, max_uses, uses_consumed, purpose, action_summary,
                 affected_resource_summary, safe_input_summary, status, revision,
                 authorizer_principal_id, decision, decision_policy_revision, decision_note,
                 decided_at, expires_at, created_at, updated_at
             ) VALUES (
                 'apr_null_dec', 'bind_null_dec', 'room_alpha', 'turn_1', 'run_root_1', 'tc_1',
                 'bot_quill', 1, 'Quill Analyst',
                 'prn_owner', 'prn_owner', 'portfolio_inspect', '1.0.0',
                 'cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc', 'res_portfolio_1', 'private_owner',
                 'prn_owner', NULL, 'local', '{\"kind\":\"local\",\"endpoint_id\":\"local_anvil\"}',
                 1, 1, 0, 'Inspect', 'Read', 'Holdings', 'acct_1', 'approved', 1,
                 'prn_owner', NULL, NULL, NULL,
                 '2026-01-10T09:01:30Z', '2026-01-10T09:15:00Z', '2026-01-10T09:01:10Z', '2026-01-10T09:01:30Z'
             )",
        ),
        (
            "private_owner disclosure to non-owner human",
            "INSERT INTO approvals (
                 approval_id, binding_ref, room_id, turn_id, run_id, tool_call_id,
                 requester_bot_id, requester_bot_version, requester_display_name,
                 owner_principal_id, acting_principal_id, tool_id, tool_version,
                 canonical_args_digest, target_resource_id, disclosure_audience_kind,
                 disclosure_principal_id, disclosure_room_id, destination_kind, destination_json,
                 policy_revision, max_uses, uses_consumed, purpose, action_summary,
                 affected_resource_summary, safe_input_summary, status, revision,
                 authorizer_principal_id, decision, decision_policy_revision, decision_note,
                 decided_at, expires_at, created_at, updated_at
             ) VALUES (
                 'apr_wrong_disc', 'bind_wrong_disc', 'room_alpha', 'turn_1', 'run_root_1', 'tc_1',
                 'bot_quill', 1, 'Quill Analyst',
                 'prn_owner', 'prn_owner', 'portfolio_inspect', '1.0.0',
                 'cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc', 'res_portfolio_1', 'private_owner',
                 'prn_member', NULL, 'local', '{\"kind\":\"local\",\"endpoint_id\":\"local_anvil\"}',
                 1, 1, 0, 'Inspect', 'Read', 'Holdings', 'acct_1', 'pending', 1,
                 NULL, NULL, NULL, NULL,
                 NULL, '2026-01-10T09:15:00Z', '2026-01-10T09:01:10Z', '2026-01-10T09:01:10Z'
             )",
        ),
        (
            "room disclosure targeting a different room",
            "INSERT INTO approvals (
                 approval_id, binding_ref, room_id, turn_id, run_id, tool_call_id,
                 requester_bot_id, requester_bot_version, requester_display_name,
                 owner_principal_id, acting_principal_id, tool_id, tool_version,
                 canonical_args_digest, target_resource_id, disclosure_audience_kind,
                 disclosure_principal_id, disclosure_room_id, destination_kind, destination_json,
                 policy_revision, max_uses, uses_consumed, purpose, action_summary,
                 affected_resource_summary, safe_input_summary, status, revision,
                 authorizer_principal_id, decision, decision_policy_revision, decision_note,
                 decided_at, expires_at, created_at, updated_at
             ) VALUES (
                 'apr_wrong_room_disc', 'bind_wrong_room_disc', 'room_alpha', 'turn_1', 'run_root_1', 'tc_1',
                 'bot_quill', 1, 'Quill Analyst',
                 'prn_owner', 'prn_owner', 'portfolio_inspect', '1.0.0',
                 'cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc', 'res_portfolio_1', 'room',
                 NULL, 'room_beta', 'local', '{\"kind\":\"local\",\"endpoint_id\":\"local_anvil\"}',
                 1, 1, 0, 'Inspect', 'Read', 'Holdings', 'acct_1', 'pending', 1,
                 NULL, NULL, NULL, NULL,
                 NULL, '2026-01-10T09:15:00Z', '2026-01-10T09:01:10Z', '2026-01-10T09:01:10Z'
             )",
        ),
        (
            "non-owner human authorizer on INSERT",
            "INSERT INTO approvals (
                 approval_id, binding_ref, room_id, turn_id, run_id, tool_call_id,
                 requester_bot_id, requester_bot_version, requester_display_name,
                 owner_principal_id, acting_principal_id, tool_id, tool_version,
                 canonical_args_digest, target_resource_id, disclosure_audience_kind,
                 disclosure_principal_id, disclosure_room_id, destination_kind, destination_json,
                 policy_revision, max_uses, uses_consumed, purpose, action_summary,
                 affected_resource_summary, safe_input_summary, status, revision,
                 authorizer_principal_id, decision, decision_policy_revision, decision_note,
                 decided_at, expires_at, created_at, updated_at
             ) VALUES (
                 'apr_wrong_auth', 'bind_wrong_auth', 'room_alpha', 'turn_1', 'run_root_1', 'tc_1',
                 'bot_quill', 1, 'Quill Analyst',
                 'prn_owner', 'prn_owner', 'portfolio_inspect', '1.0.0',
                 'cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc', 'res_portfolio_1', 'private_owner',
                 'prn_owner', NULL, 'local', '{\"kind\":\"local\",\"endpoint_id\":\"local_anvil\"}',
                 1, 1, 0, 'Inspect', 'Read', 'Holdings', 'acct_1', 'approved', 1,
                 'prn_member', 'approve', 1, NULL,
                 '2026-01-10T09:01:30Z', '2026-01-10T09:15:00Z', '2026-01-10T09:01:10Z', '2026-01-10T09:01:30Z'
             )",
        ),
    ] {
        assert!(
            sqlx::query(sql).execute(&pool).await.is_err(),
            "approval INSERT invariant must fail closed: {label}"
        );
    }

    // Valid human approve -> consume lifecycle succeeds, then decision_note/terminal mutation/delete fail closed.
    sqlx::query(
        "UPDATE approvals
         SET status = 'approved', revision = 2, authorizer_principal_id = 'prn_owner',
             decision = 'approve', decision_policy_revision = 1,
             decision_note = 'Approved for single holdings lookup',
             decided_at = '2026-01-10T09:02:00Z', updated_at = '2026-01-10T09:02:00Z'
         WHERE approval_id = 'apr_1'",
    )
    .execute(&pool)
    .await
    .expect("human owner approves pending approval");

    assert!(
        sqlx::query(
            "UPDATE approvals SET decision_note = 'Rewritten rationale' WHERE approval_id = 'apr_1'"
        )
        .execute(&pool)
        .await
        .is_err(),
        "mutating approval decision_note after decision must fail closed"
    );

    sqlx::query(
        "UPDATE approvals
         SET status = 'consumed', uses_consumed = 1, revision = 3,
             updated_at = '2026-01-10T09:02:05Z'
         WHERE approval_id = 'apr_1'",
    )
    .execute(&pool)
    .await
    .expect("single-use consumption succeeds once");

    for (label, sql) in [
        (
            "resetting consumed approval back to approved",
            "UPDATE approvals SET status = 'approved', uses_consumed = 0, revision = 4 WHERE approval_id = 'apr_1'",
        ),
        (
            "mutating decision_note on consumed approval",
            "UPDATE approvals SET decision_note = 'Tampered after consumption' WHERE approval_id = 'apr_1'",
        ),
        (
            "bumping revision/updated_at on consumed approval",
            "UPDATE approvals SET revision = 4, updated_at = '2026-01-10T09:02:10Z' WHERE approval_id = 'apr_1'",
        ),
    ] {
        assert!(
            sqlx::query(sql).execute(&pool).await.is_err(),
            "terminal approval lock must fail closed: {label}"
        );
    }
    assert!(
        sqlx::query("DELETE FROM approvals WHERE approval_id = 'apr_1'")
            .execute(&pool)
            .await
            .is_err(),
        "approvals cannot be deleted"
    );

    // 4. tool_calls generation fencing, terminal locks, and bot_runs destination/uncertainty/terminal locks.
    // Stale execution_generation on tool_calls INSERT fails closed.
    assert!(
        sqlx::query(
            "INSERT INTO tool_calls (
                 tool_call_id, run_id, turn_id, room_id, bot_id, bot_version,
                 tool_id, tool_version, status, revision, execution_generation, execution_mode,
                 canonical_args_digest, safe_input_summary, isolation_json, requested_at
             ) VALUES (
                 'tc_stale_gen', 'run_root_1', 'turn_1', 'room_alpha', 'bot_quill', 1,
                 'portfolio_inspect', '1.0.0', 'requested', 1, 99, 'synthetic',
                 ?, 'Stale generation tool call',
                 '{\"backend\":\"synthetic\",\"network_egress\":\"none\",\"read_only_root_fs\":true}',
                 '2026-01-10T09:02:06Z'
             )",
        )
        .bind(SAMPLE_DIGEST_C)
        .execute(&pool)
        .await
        .is_err(),
        "tool_calls INSERT with mismatched execution_generation must fail closed"
    );

    // Complete tc_1, then verify terminal fields cannot be rewritten while monotonic post_revocation_redacted succeeds.
    sqlx::query(
        "UPDATE tool_calls
         SET status = 'completed', revision = 2, outcome_summary = 'Returned 3 holdings',
             completed_at = '2026-01-10T09:02:10Z'
         WHERE tool_call_id = 'tc_1'",
    )
    .execute(&pool)
    .await
    .expect("completing tool call succeeds");

    for (label, sql) in [
        (
            "tool_calls leaving terminal status",
            "UPDATE tool_calls SET status = 'running', revision = 3, completed_at = NULL WHERE tool_call_id = 'tc_1'",
        ),
        (
            "tool_calls mutating terminal outcome_summary",
            "UPDATE tool_calls SET outcome_summary = 'Tampered outcome', revision = 3 WHERE tool_call_id = 'tc_1'",
        ),
        (
            "tool_calls mutating terminal tokens_used",
            "UPDATE tool_calls SET tokens_used = 999, revision = 3 WHERE tool_call_id = 'tc_1'",
        ),
    ] {
        assert!(
            sqlx::query(sql).execute(&pool).await.is_err(),
            "terminal tool_calls invariant must fail closed: {label}"
        );
    }
    sqlx::query(
        "UPDATE tool_calls SET post_revocation_redacted = 1, revision = 3 WHERE tool_call_id = 'tc_1'",
    )
    .execute(&pool)
    .await
    .expect("monotonic post_revocation_redacted 0 -> 1 succeeds on terminal tool_calls");
    assert!(
        sqlx::query(
            "UPDATE tool_calls SET post_revocation_redacted = 0, revision = 4 WHERE tool_call_id = 'tc_1'",
        )
        .execute(&pool)
        .await
        .is_err(),
        "reverting post_revocation_redacted 1 -> 0 must fail closed"
    );

    // bot_runs destination immutability, policy_revision monotonicity, and has_uncertain_external_effect monotonicity.
    for (label, sql) in [
        (
            "changing destination_kind mid-run",
            "UPDATE bot_runs SET destination_kind = 'external' WHERE run_id = 'run_root_1'",
        ),
        (
            "changing destination_json mid-run",
            "UPDATE bot_runs SET destination_json = '{\"kind\":\"external\",\"destination_id\":\"ext_1\"}' WHERE run_id = 'run_root_1'",
        ),
        (
            "regressing policy_revision mid-run",
            "UPDATE bot_runs SET policy_revision = 0 WHERE run_id = 'run_root_1'",
        ),
    ] {
        assert!(
            sqlx::query(sql).execute(&pool).await.is_err(),
            "active bot_runs invariant must fail closed: {label}"
        );
    }

    // Setting has_uncertain_external_effect = 1 succeeds, then clearing it back to 0 fails closed.
    sqlx::query(
        "UPDATE bot_runs SET has_uncertain_external_effect = 1 WHERE run_id = 'run_root_1'",
    )
    .execute(&pool)
    .await
    .expect("setting has_uncertain_external_effect = 1 succeeds");
    assert!(
        sqlx::query(
            "UPDATE bot_runs SET has_uncertain_external_effect = 0 WHERE run_id = 'run_root_1'"
        )
        .execute(&pool)
        .await
        .is_err(),
        "clearing has_uncertain_external_effect 1 -> 0 must fail closed"
    );

    // Cancelling the run advances generation and fences stale lease renewal, new tool calls, and terminal rewrites.
    sqlx::query(
        "UPDATE bot_runs
         SET status = 'cancelled', revision = 3, execution_generation = 2,
             completion_outcome = 'cancelled', completed_at = '2026-01-10T09:03:00Z',
             updated_at = '2026-01-10T09:03:00Z'
         WHERE run_id = 'run_root_1'",
    )
    .execute(&pool)
    .await
    .expect("cancelling run with generation bump succeeds");

    assert!(
        sqlx::query(
            "UPDATE bot_run_leases SET heartbeat_at = '2026-01-10T09:03:10Z' WHERE run_id = 'run_root_1'",
        )
        .execute(&pool)
        .await
        .is_err(),
        "stale lease renewal after run cancellation/generation bump must fail closed"
    );
    assert!(
        sqlx::query(
            "INSERT INTO tool_calls (
                 tool_call_id, run_id, turn_id, room_id, bot_id, bot_version,
                 tool_id, tool_version, status, revision, execution_generation, execution_mode,
                 canonical_args_digest, safe_input_summary, isolation_json, requested_at
             ) VALUES (
                 'tc_after_cancel', 'run_root_1', 'turn_1', 'room_alpha', 'bot_quill', 1,
                 'portfolio_inspect', '1.0.0', 'requested', 1, 2, 'synthetic',
                 ?, 'Post-cancel tool call',
                 '{\"backend\":\"synthetic\",\"network_egress\":\"none\",\"read_only_root_fs\":true}',
                 '2026-01-10T09:03:05Z'
             )",
        )
        .bind(SAMPLE_DIGEST_C)
        .execute(&pool)
        .await
        .is_err(),
        "tool_calls INSERT on terminal bot_runs must fail closed"
    );
    for (label, sql) in [
        (
            "mutating terminal bot_runs outcome fields",
            "UPDATE bot_runs SET completion_outcome = 'complete', failure_detail = 'tampered' WHERE run_id = 'run_root_1'",
        ),
        (
            "advancing revision on terminal bot_runs",
            "UPDATE bot_runs SET revision = 4 WHERE run_id = 'run_root_1'",
        ),
        (
            "advancing execution_generation on terminal bot_runs",
            "UPDATE bot_runs SET execution_generation = 3 WHERE run_id = 'run_root_1'",
        ),
        (
            "updating updated_at on terminal bot_runs",
            "UPDATE bot_runs SET updated_at = '2026-01-10T09:05:00Z' WHERE run_id = 'run_root_1'",
        ),
    ] {
        assert!(
            sqlx::query(sql).execute(&pool).await.is_err(),
            "terminal bot_runs lock must fail closed: {label}"
        );
    }

    // Unreferenced bot_runs and tool_calls receipts cannot be deleted directly.
    sqlx::query(
        "INSERT INTO bot_runs (
             run_id, turn_id, room_id, bot_id, bot_version, bot_principal_id,
             initiating_principal_id, parent_run_id, root_run_id, status, revision,
             execution_generation, execution_mode, selected_harness_id, selected_model_id,
             destination_kind, destination_json, policy_revision,
             remaining_time_ms, remaining_tokens, remaining_tool_calls, remaining_handoffs,
             created_at, updated_at
         ) VALUES (
             'run_unref_1', 'turn_unref', 'room_alpha', 'bot_quill', 1, 'bot_quill',
             'prn_owner', NULL, 'run_unref_1', 'running', 1, 1, 'synthetic', 'synthetic',
             'synthetic-desk-v1', 'local', '{\"kind\":\"local\",\"endpoint_id\":\"local_anvil\"}',
             1, 60000, 16000, 8, 2, '2026-01-10T09:03:00Z', '2026-01-10T09:03:00Z'
         )",
    )
    .execute(&pool)
    .await
    .expect("insert unreferenced active run for delete/replace checks");
    sqlx::query(
        "INSERT INTO tool_calls (
             tool_call_id, run_id, turn_id, room_id, bot_id, bot_version,
             tool_id, tool_version, status, revision, execution_generation, execution_mode,
             canonical_args_digest, safe_input_summary, isolation_json, requested_at
         ) VALUES (
             'tc_unref_1', 'run_unref_1', 'turn_unref', 'room_alpha', 'bot_quill', 1,
             'portfolio_inspect', '1.0.0', 'requested', 1, 1, 'synthetic',
             ?, 'Unreferenced tool call receipt',
             '{\"backend\":\"synthetic\",\"network_egress\":\"none\",\"read_only_root_fs\":true}',
             '2026-01-10T09:03:02Z'
         )",
    )
    .bind(SAMPLE_DIGEST_C)
    .execute(&pool)
    .await
    .expect("insert unreferenced tool call for delete/replace checks");

    let del_tc_err = sqlx::query("DELETE FROM tool_calls WHERE tool_call_id = 'tc_unref_1'")
        .execute(&pool)
        .await
        .expect_err("deleting unreferenced tool_calls must fail closed");
    assert!(
        del_tc_err
            .to_string()
            .contains("tool call receipts cannot be deleted"),
        "tool_calls_no_delete trigger must fire, got: {del_tc_err}"
    );
    let del_run_err = sqlx::query("DELETE FROM bot_runs WHERE run_id = 'run_unref_1'")
        .execute(&pool)
        .await
        .expect_err("deleting bot_runs must fail closed");
    assert!(
        del_run_err
            .to_string()
            .contains("bot runs cannot be deleted"),
        "bot_runs_no_delete trigger must fire, got: {del_run_err}"
    );

    // 5. Tool manifests are immutable (except disablement) and undeletable.
    assert!(
        sqlx::query("UPDATE tool_manifests SET description = 'Tampered' WHERE tool_id = 'portfolio_inspect' AND version = '1.0.0'")
            .execute(&pool)
            .await
            .is_err(),
        "mutating tool_manifests contract fields must fail closed"
    );
    assert!(
        sqlx::query(
            "DELETE FROM tool_manifests WHERE tool_id = 'portfolio_inspect' AND version = '1.0.0'"
        )
        .execute(&pool)
        .await
        .is_err(),
        "deleting tool_manifests must fail closed"
    );
    sqlx::query(
        "UPDATE tool_manifests
         SET status = 'disabled', revision = 2,
             disabled_at = '2026-01-10T09:04:00Z', updated_at = '2026-01-10T09:04:00Z'
         WHERE tool_id = 'portfolio_inspect' AND version = '1.0.0'",
    )
    .execute(&pool)
    .await
    .expect("disabling tool manifest succeeds while preserving historical receipts");

    // 6. Redacted runtime_audit_records enforces redacted=1, human authorizer and append-only.
    assert!(
        sqlx::query(
            "INSERT INTO runtime_audit_records (
                 audit_event_id, room_id, principal_id, authorizer_principal_id,
                 action_kind, policy_decision, policy_revision, outcome_code,
                 outcome_summary, redacted, occurred_at
             ) VALUES (
                 'aud_unredacted', 'room_alpha', 'prn_owner', NULL,
                 'approval_decided', 'allow', 1, 'ok', 'Unredacted', 0, '2026-01-10T09:04:00Z'
             )",
        )
        .execute(&pool)
        .await
        .is_err(),
        "redacted = 0 audit record must fail closed"
    );
    assert!(
        sqlx::query(
            "INSERT INTO runtime_audit_records (
                 audit_event_id, room_id, principal_id, authorizer_principal_id,
                 action_kind, policy_decision, policy_revision, outcome_code,
                 outcome_summary, redacted, occurred_at
             ) VALUES (
                 'aud_bot_auth', 'room_alpha', 'prn_owner', 'bot_quill',
                 'approval_decided', 'deny', 1, 'bot_forbidden', 'Denied', 1, '2026-01-10T09:04:00Z'
             )",
        )
        .execute(&pool)
        .await
        .is_err(),
        "bot authorizer on runtime_audit_records must fail closed"
    );
    sqlx::query(
        "INSERT INTO runtime_audit_records (
             audit_event_id, room_id, principal_id, authorizer_principal_id,
             bot_id, bot_version, run_id, execution_generation,
             tool_id, tool_version, tool_call_id, approval_id,
             action_kind, policy_decision, policy_revision, outcome_code,
             outcome_summary, redacted, occurred_at
         ) VALUES (
             'aud_1', 'room_alpha', 'prn_owner', 'prn_owner',
             'bot_quill', 1, 'run_root_1', 1,
             'portfolio_inspect', '1.0.0', 'tc_1', 'apr_1',
             'approval_consumed', 'allow', 1, 'approval.consumed',
             'Single-use approval consumed for portfolio_inspect@1.0.0', 1, '2026-01-10T09:02:05Z'
         )",
    )
    .execute(&pool)
    .await
    .expect("insert valid redacted audit record");

    assert!(
        sqlx::query("UPDATE runtime_audit_records SET outcome_summary = 'Tampered' WHERE audit_event_id = 'aud_1'")
            .execute(&pool)
            .await
            .is_err(),
        "updating append-only runtime_audit_records must fail closed"
    );
    assert!(
        sqlx::query("DELETE FROM runtime_audit_records WHERE audit_event_id = 'aud_1'")
            .execute(&pool)
            .await
            .is_err(),
        "deleting append-only runtime_audit_records must fail closed"
    );

    // 7. INSERT OR REPLACE fails closed across all v5 immutable/append-only/fenced tables
    //    even under SQLite's default recursive_triggers = OFF.
    for (label, sql) in [
        (
            "INSERT OR REPLACE on runtime_audit_records",
            "INSERT OR REPLACE INTO runtime_audit_records (
                 audit_event_id, room_id, principal_id, authorizer_principal_id,
                 action_kind, policy_decision, policy_revision, outcome_code,
                 outcome_summary, redacted, occurred_at
             ) VALUES (
                 'aud_1', 'room_alpha', 'prn_owner', 'prn_owner',
                 'approval_decided', 'allow', 1, 'tampered',
                 'Overwritten via replace', 1, '2026-01-10T09:05:00Z'
             )",
        ),
        (
            "INSERT OR REPLACE on approvals by approval_id",
            "INSERT OR REPLACE INTO approvals (
                 approval_id, binding_ref, room_id, turn_id, run_id, tool_call_id,
                 requester_bot_id, requester_bot_version, requester_display_name,
                 owner_principal_id, acting_principal_id, tool_id, tool_version,
                 canonical_args_digest, target_resource_id, disclosure_audience_kind,
                 disclosure_principal_id, disclosure_room_id, destination_kind, destination_json,
                 policy_revision, max_uses, uses_consumed, purpose, action_summary,
                 affected_resource_summary, safe_input_summary, status, revision,
                 authorizer_principal_id, decision, decision_policy_revision, decision_note,
                 decided_at, expires_at, created_at, updated_at
             ) VALUES (
                 'apr_1', 'bind_replace_1', 'room_alpha', 'turn_1', 'run_root_1', 'tc_1',
                 'bot_quill', 1, 'Quill Analyst',
                 'prn_owner', 'prn_owner', 'portfolio_inspect', '1.0.0',
                 'cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc', 'res_portfolio_1', 'private_owner',
                 'prn_owner', NULL, 'local', '{\"kind\":\"local\",\"endpoint_id\":\"local_anvil\"}',
                 1, 1, 0, 'Reset single-use', 'Read', 'Holdings', 'acct_1', 'pending', 1,
                 NULL, NULL, NULL, NULL,
                 NULL, '2026-01-10T09:15:00Z', '2026-01-10T09:05:00Z', '2026-01-10T09:05:00Z'
             )",
        ),
        (
            "INSERT OR REPLACE on approvals by binding_ref",
            "INSERT OR REPLACE INTO approvals (
                 approval_id, binding_ref, room_id, turn_id, run_id, tool_call_id,
                 requester_bot_id, requester_bot_version, requester_display_name,
                 owner_principal_id, acting_principal_id, tool_id, tool_version,
                 canonical_args_digest, target_resource_id, disclosure_audience_kind,
                 disclosure_principal_id, disclosure_room_id, destination_kind, destination_json,
                 policy_revision, max_uses, uses_consumed, purpose, action_summary,
                 affected_resource_summary, safe_input_summary, status, revision,
                 authorizer_principal_id, decision, decision_policy_revision, decision_note,
                 decided_at, expires_at, created_at, updated_at
             ) VALUES (
                 'apr_replace_ref', 'bind_1', 'room_alpha', 'turn_1', 'run_root_1', 'tc_1',
                 'bot_quill', 1, 'Quill Analyst',
                 'prn_owner', 'prn_owner', 'portfolio_inspect', '1.0.0',
                 'cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc', 'res_portfolio_1', 'private_owner',
                 'prn_owner', NULL, 'local', '{\"kind\":\"local\",\"endpoint_id\":\"local_anvil\"}',
                 1, 1, 0, 'Reset via binding_ref', 'Read', 'Holdings', 'acct_1', 'pending', 1,
                 NULL, NULL, NULL, NULL,
                 NULL, '2026-01-10T09:15:00Z', '2026-01-10T09:05:00Z', '2026-01-10T09:05:00Z'
             )",
        ),
        (
            "INSERT OR REPLACE on tool_manifests",
            "INSERT OR REPLACE INTO tool_manifests (
                 tool_id, version, revision, status, display_name, description, effect_class,
                 required_scopes_json, service_dependencies_json, allowed_destinations_json,
                 approval_required, input_schema_digest, output_schema_digest,
                 input_schema_summary, output_schema_summary, resource_limits_json,
                 container_isolation_required, approved_by_principal_id,
                 created_at, updated_at, disabled_at
             ) VALUES (
                 'portfolio_inspect', '1.0.0', 1, 'enabled', 'Tampered',
                 'Overwritten manifest', 'read_only',
                 '[]', '[]', '[\"local_anvil\"]',
                 0, 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
                 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb',
                 'in', 'out', '{}', 1, 'prn_owner',
                 '2026-01-10T09:05:00Z', '2026-01-10T09:05:00Z', NULL
             )",
        ),
        (
            "INSERT OR REPLACE on bots by bot_id",
            "INSERT OR REPLACE INTO bots (
                 bot_id, principal_id, operator_principal_id, status, current_version, revision,
                 created_at, updated_at, disabled_at
             ) VALUES (
                 'bot_quill', 'bot_quill', 'prn_owner', 'active', 1, 1,
                 '2026-01-10T09:05:00Z', '2026-01-10T09:05:00Z', NULL
             )",
        ),
        (
            "INSERT OR REPLACE on bots by principal_id",
            "INSERT OR REPLACE INTO bots (
                 bot_id, principal_id, operator_principal_id, status, current_version, revision,
                 created_at, updated_at, disabled_at
             ) VALUES (
                 'bot_alias', 'bot_quill', 'prn_owner', 'active', 1, 1,
                 '2026-01-10T09:05:00Z', '2026-01-10T09:05:00Z', NULL
             )",
        ),
        (
            "INSERT OR REPLACE on bot_room_grants",
            "INSERT OR REPLACE INTO bot_room_grants (
                 room_id, bot_id, policy_revision, granted_capabilities_json, denied_capabilities_json,
                 allowed_tool_ids_json, effective_processing_policy_json,
                 personal_resource_access_granted, private_publish_permission_granted,
                 granted_by_principal_id, updated_at
             ) VALUES (
                 'room_alpha', 'bot_quill', 0, '[]', '[]',
                 '[]', '{}', 1, 1, 'prn_owner', '2026-01-10T09:05:00Z'
             )",
        ),
        (
            "INSERT OR REPLACE on bot_runs",
            "INSERT OR REPLACE INTO bot_runs (
                 run_id, turn_id, room_id, bot_id, bot_version, bot_principal_id,
                 initiating_principal_id, parent_run_id, root_run_id, status, revision,
                 execution_generation, execution_mode, selected_harness_id, selected_model_id,
                 destination_kind, destination_json, policy_revision,
                 remaining_time_ms, remaining_tokens, remaining_tool_calls, remaining_handoffs,
                 created_at, updated_at
             ) VALUES (
                 'run_root_1', 'turn_1', 'room_alpha', 'bot_quill', 1, 'bot_quill',
                 'prn_owner', NULL, 'run_root_1', 'queued', 1, 1, 'synthetic', 'synthetic',
                 'synthetic-desk-v1', 'local', '{\"kind\":\"local\",\"endpoint_id\":\"local_anvil\"}',
                 1, 60000, 16000, 8, 2, '2026-01-10T09:05:00Z', '2026-01-10T09:05:00Z'
             )",
        ),
        (
            "INSERT OR REPLACE on bot_run_leases",
            "INSERT OR REPLACE INTO bot_run_leases (
                 run_id, room_id, lease_owner, execution_generation,
                 acquired_at, heartbeat_at, expires_at
             ) VALUES (
                 'run_root_1', 'room_alpha', 'worker-hijack', 2,
                 '2026-01-10T09:05:00Z', '2026-01-10T09:05:00Z', '2026-01-10T09:06:00Z'
             )",
        ),
        (
            "INSERT OR REPLACE on tool_calls",
            "INSERT OR REPLACE INTO tool_calls (
                 tool_call_id, run_id, turn_id, room_id, bot_id, bot_version,
                 tool_id, tool_version, status, revision, execution_generation, execution_mode,
                 canonical_args_digest, safe_input_summary, isolation_json, requested_at
             ) VALUES (
                 'tc_1', 'run_root_1', 'turn_1', 'room_alpha', 'bot_quill', 1,
                 'portfolio_inspect', '1.0.0', 'requested', 1, 2, 'synthetic',
                 'cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc',
                 'Replaced receipt',
                 '{\"backend\":\"synthetic\",\"network_egress\":\"none\",\"read_only_root_fs\":true}',
                 '2026-01-10T09:05:00Z'
             )",
        ),
    ] {
        let err = sqlx::query(sql)
            .execute(&pool)
            .await
            .expect_err(&format!("no-replace guard must fail closed: {label}"));
        assert!(
            err.to_string().contains("INSERT OR REPLACE"),
            "expected *_no_replace_insert trigger message for {label}, got: {err}"
        );
    }

    pool.close().await;
}

#[tokio::test]
async fn durable_runtime_sse_events_persist_and_replay_in_order_while_malformed_and_undeclared_fail_closed()
 {
    let dir = TestDir::new("events");
    let path = dir.path().join("events.sqlite3");
    let pool = startup::open_local(&path, true)
        .await
        .expect("open fresh v5 store");

    let tx_store = AtomicMutationStore::new(pool.clone());
    let event_store = EventStore::new(pool.clone());
    let owner = PrincipalId::parse(startup::SEED_OWNER_PRINCIPAL_ID).expect("owner id");
    let room_id = RoomId::parse(startup::SEED_ROOM_ID).expect("room id");

    let valid_events = [
        (
            "run_evt_1",
            "evt_rt.0001",
            "botrun.status",
            json!({
                "run_id": "run_evt_1",
                "turn_id": "turn_1",
                "bot_id": "bot_quill",
                "bot_version": 1,
                "status": "running",
                "revision": 1,
                "execution_generation": 1,
                "execution_mode": "synthetic",
                "has_uncertain_external_effect": false,
                "contribution_id": null,
                "failure_code": null
            }),
        ),
        (
            "tc_evt_1",
            "evt_rt.0002",
            "toolcall.status",
            json!({
                "tool_call_id": "tc_evt_1",
                "run_id": "run_evt_1",
                "turn_id": "turn_1",
                "bot_id": "bot_quill",
                "tool_id": "portfolio_inspect",
                "tool_version": "1.0.0",
                "status": "awaiting_approval",
                "revision": 1,
                "execution_generation": 1,
                "execution_mode": "synthetic",
                "approval_id": "apr_evt_1",
                "evidence_ids": ["evi_1", "evi_2"],
                "safe_input_summary": "Inspect holdings",
                "outcome_summary": null
            }),
        ),
        (
            "apr_evt_1",
            "evt_rt.0003",
            "approval.requested",
            json!({
                "approval_id": "apr_evt_1",
                "run_id": "run_evt_1",
                "tool_call_id": "tc_evt_1",
                "requester_bot_id": "bot_quill",
                "owner_principal_id": "prn_owner_human",
                "tool_id": "portfolio_inspect",
                "tool_version": "1.0.0",
                "canonical_args_digest": SAMPLE_DIGEST_C,
                "target_resource_id": "res_portfolio_1",
                "disclosure_audience_kind": "private_owner",
                "destination_kind": "local",
                "policy_revision": 1,
                "max_uses": 1,
                "expires_at": "2026-01-10T09:15:00Z",
                "revision": 1,
                "purpose": "Inspect primary holdings for synthesis"
            }),
        ),
        (
            "apr_evt_2",
            "evt_rt.0004",
            "approval.resolved",
            json!({
                "approval_id": "apr_evt_2",
                "run_id": "run_evt_1",
                "tool_call_id": "tc_evt_1",
                "status": "consumed",
                "revision": 1,
                "policy_revision": 1,
                "uses_consumed": 1,
                "authorizer_principal_id": "prn_owner_human",
                "decision": "approve",
                "resolved_at": "2026-01-10T09:02:05Z"
            }),
        ),
    ];

    for (idx, (resource_id, event_id, event_type, payload)) in valid_events.iter().enumerate() {
        let new_event = NewEvent::new(
            EventId::parse(*event_id).expect("event id"),
            *event_type,
            payload.to_string(),
            "2026-01-10T09:02:05Z",
        )
        .expect("valid runtime event payload must parse");

        tx_store
            .create_resource(CreateResourceMutation {
                actor_principal_id: owner.clone(),
                operation: format!("runtime.emit.{idx}"),
                idempotency_key: IdempotencyKey::parse(format!("idem-runtime-evt-{idx:04}"))
                    .expect("idempotency key"),
                request_fingerprint: RequestFingerprint::from_bytes([idx as u8 + 1; 32]),
                room_id: room_id.clone(),
                resource_id: ResourceId::parse(*resource_id).expect("resource id"),
                expected_room_revision: None,
                unmatchable_expected_room_revision: None,
                final_room_revision_json_pointer: None,
                state_json: json!({ "kind": event_type }).to_string(),
                occurred_at: "2026-01-10T09:02:05Z".to_owned(),
                events: vec![new_event],
            })
            .await
            .expect("commit runtime durable event");
    }

    // Replay all 4 events in room-sequence order through EventStore.
    let limits = ReplayLimits {
        event_cap: 16,
        byte_cap: 65_536,
    };
    let decision = event_store
        .replay(&owner, &room_id, Some(ReplayCursor::Sequence(0)), limits)
        .await
        .expect("open replay window");
    let window = match decision {
        ReplayDecision::Events(window) => window,
        other => panic!("expected ReplayDecision::Events, got {other:?}"),
    };
    assert_eq!(window.latest_sequence(), 4);

    let page = match event_store
        .replay_page(&owner, &room_id, 0, window.latest_sequence(), limits)
        .await
        .expect("fetch replay page")
    {
        ReplayPageDecision::Events(page) => page.into_events(),
        other => panic!("expected ReplayPageDecision::Events, got {other:?}"),
    };
    assert_eq!(page.len(), 4);
    let types: Vec<(i64, &str)> = page
        .iter()
        .map(|ev| (ev.room_sequence(), ev.event_type()))
        .collect();
    assert_eq!(
        types,
        vec![
            (1, "botrun.status"),
            (2, "toolcall.status"),
            (3, "approval.requested"),
            (4, "approval.resolved"),
        ]
    );
    for event in &page {
        let env = event.envelope().expect("build SSE envelope");
        assert_eq!(env["room_id"], startup::SEED_ROOM_ID);
        assert_eq!(env["event_type"], event.event_type());
        assert_eq!(env["room_seq"], event.room_sequence());
        assert_eq!(env["entity_id"], event.entity_id().as_str());
        assert_eq!(env["entity_revision"], event.entity_revision().get());
    }

    // Malformed payloads and undeclared event types fail closed at NewEvent::new.
    let bad_cases = [
        (
            "undeclared event type",
            "runtime.undeclared",
            json!({ "id": "res_1" }),
        ),
        (
            "underscore event name violates dotted contract",
            "bot_run_status",
            json!({ "run_id": "run_1" }),
        ),
        (
            "botrun.status extra unknown field",
            "botrun.status",
            json!({
                "run_id": "run_1", "turn_id": "turn_1", "bot_id": "bot_1", "bot_version": 1,
                "status": "running", "revision": 1, "execution_generation": 1,
                "execution_mode": "synthetic", "extra_field": true
            }),
        ),
        (
            "botrun.status null for non-nullable bool",
            "botrun.status",
            json!({
                "run_id": "run_1", "turn_id": "turn_1", "bot_id": "bot_1", "bot_version": 1,
                "status": "running", "revision": 1, "execution_generation": 1,
                "execution_mode": "synthetic", "has_uncertain_external_effect": null
            }),
        ),
        (
            "botrun.status zero bot_version",
            "botrun.status",
            json!({
                "run_id": "run_1", "turn_id": "turn_1", "bot_id": "bot_1", "bot_version": 0,
                "status": "running", "revision": 1, "execution_generation": 1,
                "execution_mode": "synthetic"
            }),
        ),
        (
            "toolcall.status duplicate evidence_ids",
            "toolcall.status",
            json!({
                "tool_call_id": "tc_1", "run_id": "run_1", "turn_id": "turn_1", "bot_id": "bot_1",
                "tool_id": "portfolio_inspect", "tool_version": "1.0.0", "status": "completed",
                "revision": 1, "execution_generation": 1, "execution_mode": "synthetic",
                "evidence_ids": ["evi_1", "evi_1"]
            }),
        ),
        (
            "approval.requested standing approval max_uses = 2",
            "approval.requested",
            json!({
                "approval_id": "apr_1", "run_id": "run_1", "tool_call_id": "tc_1",
                "requester_bot_id": "bot_1", "owner_principal_id": "prn_owner",
                "tool_id": "portfolio_inspect", "tool_version": "1.0.0",
                "canonical_args_digest": SAMPLE_DIGEST_C, "target_resource_id": "res_1",
                "disclosure_audience_kind": "private_owner", "destination_kind": "local",
                "policy_revision": 1, "max_uses": 2, "expires_at": "2026-01-10T09:15:00Z",
                "revision": 1
            }),
        ),
        (
            "approval.requested non-hex canonical_args_digest",
            "approval.requested",
            json!({
                "approval_id": "apr_1", "run_id": "run_1", "tool_call_id": "tc_1",
                "requester_bot_id": "bot_1", "owner_principal_id": "prn_owner",
                "tool_id": "portfolio_inspect", "tool_version": "1.0.0",
                "canonical_args_digest": "not-a-sha256", "target_resource_id": "res_1",
                "disclosure_audience_kind": "private_owner", "destination_kind": "local",
                "policy_revision": 1, "max_uses": 1, "expires_at": "2026-01-10T09:15:00Z",
                "revision": 1
            }),
        ),
        (
            "approval.resolved uses_consumed > 1",
            "approval.resolved",
            json!({
                "approval_id": "apr_1", "run_id": "run_1", "tool_call_id": "tc_1",
                "status": "consumed", "revision": 1, "policy_revision": 1, "uses_consumed": 2
            }),
        ),
        (
            "approval.resolved invalid status pending",
            "approval.resolved",
            json!({
                "approval_id": "apr_1", "run_id": "run_1", "tool_call_id": "tc_1",
                "status": "pending", "revision": 1, "policy_revision": 1, "uses_consumed": 0
            }),
        ),
        (
            "approval.resolved consumed with uses_consumed = 0",
            "approval.resolved",
            json!({
                "approval_id": "apr_1", "run_id": "run_1", "tool_call_id": "tc_1",
                "status": "consumed", "revision": 1, "policy_revision": 1, "uses_consumed": 0,
                "authorizer_principal_id": "prn_owner", "decision": "approve"
            }),
        ),
        (
            "approval.resolved consumed with deny decision",
            "approval.resolved",
            json!({
                "approval_id": "apr_1", "run_id": "run_1", "tool_call_id": "tc_1",
                "status": "consumed", "revision": 1, "policy_revision": 1, "uses_consumed": 1,
                "authorizer_principal_id": "prn_owner", "decision": "deny"
            }),
        ),
        (
            "approval.resolved approved without authorizer",
            "approval.resolved",
            json!({
                "approval_id": "apr_1", "run_id": "run_1", "tool_call_id": "tc_1",
                "status": "approved", "revision": 1, "policy_revision": 1, "uses_consumed": 0,
                "authorizer_principal_id": null, "decision": "approve"
            }),
        ),
        (
            "approval.resolved denied with approve decision",
            "approval.resolved",
            json!({
                "approval_id": "apr_1", "run_id": "run_1", "tool_call_id": "tc_1",
                "status": "denied", "revision": 1, "policy_revision": 1, "uses_consumed": 0,
                "authorizer_principal_id": "prn_owner", "decision": "approve"
            }),
        ),
        (
            "approval.resolved cancelled with authorizer but null decision",
            "approval.resolved",
            json!({
                "approval_id": "apr_1", "run_id": "run_1", "tool_call_id": "tc_1",
                "status": "cancelled", "revision": 1, "policy_revision": 1, "uses_consumed": 0,
                "authorizer_principal_id": "prn_owner", "decision": null
            }),
        ),
        (
            "approval.resolved expired with deny decision",
            "approval.resolved",
            json!({
                "approval_id": "apr_1", "run_id": "run_1", "tool_call_id": "tc_1",
                "status": "expired", "revision": 1, "policy_revision": 1, "uses_consumed": 0,
                "authorizer_principal_id": "prn_owner", "decision": "deny"
            }),
        ),
        (
            "approval.resolved cancelled with uses_consumed = 1",
            "approval.resolved",
            json!({
                "approval_id": "apr_1", "run_id": "run_1", "tool_call_id": "tc_1",
                "status": "cancelled", "revision": 1, "policy_revision": 1, "uses_consumed": 1,
                "authorizer_principal_id": null, "decision": null
            }),
        ),
        (
            "toolcall.status whitespace-only safe_input_summary",
            "toolcall.status",
            json!({
                "tool_call_id": "tc_1", "run_id": "run_1", "turn_id": "turn_1", "bot_id": "bot_1",
                "tool_id": "portfolio_inspect", "tool_version": "1.0.0", "status": "running",
                "revision": 1, "execution_generation": 1, "execution_mode": "synthetic",
                "safe_input_summary": "   \t\n  "
            }),
        ),
        (
            "approval.requested whitespace-only purpose",
            "approval.requested",
            json!({
                "approval_id": "apr_1", "run_id": "run_1", "tool_call_id": "tc_1",
                "requester_bot_id": "bot_1", "owner_principal_id": "prn_owner",
                "tool_id": "portfolio_inspect", "tool_version": "1.0.0",
                "canonical_args_digest": SAMPLE_DIGEST_C, "target_resource_id": "res_1",
                "disclosure_audience_kind": "private_owner", "destination_kind": "local",
                "policy_revision": 1, "max_uses": 1, "expires_at": "2026-01-10T09:15:00Z",
                "revision": 1, "purpose": "   "
            }),
        ),
    ];
    for (label, event_type, payload) in bad_cases {
        let err = NewEvent::new(
            EventId::parse("evt_bad.0001").expect("event id"),
            event_type,
            payload.to_string(),
            "2026-01-10T09:02:05Z",
        )
        .expect_err(&format!(
            "expected NewEvent::new to fail closed for {label}"
        ));
        assert!(
            matches!(err, MutationError::InvalidMutation(_)),
            "expected InvalidMutation for {label}, got {err:?}"
        );
    }

    // Tampered persisted rows (undeclared event_type or corrupted payload) fail closed on EventStore replay.
    sqlx::query(
        "UPDATE durable_events SET event_type = 'runtime.unknown' WHERE event_id = 'evt_rt.0001'",
    )
    .execute(&pool)
    .await
    .expect("tamper event_type directly in sqlite");
    let err = event_store
        .committed_range(&room_id, 1, 1)
        .await
        .expect_err("EventStore must fail closed on undeclared event type");
    assert!(
        matches!(err, EventStoreError::CorruptData("undeclared event type")),
        "expected undeclared event type error, got {err:?}"
    );

    sqlx::query("UPDATE durable_events SET event_type = 'botrun.status', payload_json = '{\"run_id\":\"run_evt_1\"}' WHERE event_id = 'evt_rt.0001'")
        .execute(&pool)
        .await
        .expect("tamper payload_json directly in sqlite");
    let err = event_store
        .committed_range(&room_id, 1, 1)
        .await
        .expect_err("EventStore must fail closed on malformed runtime payload");
    assert!(
        matches!(err, EventStoreError::CorruptData(_)),
        "expected CorruptData on malformed payload, got {err:?}"
    );

    // Revision mismatch between durable_events.entity_revision and payload.revision fails closed.
    sqlx::query("UPDATE durable_events SET entity_revision = 9 WHERE event_id = 'evt_rt.0004'")
        .execute(&pool)
        .await
        .expect("tamper entity_revision directly in sqlite");
    let err = event_store
        .committed_range(&room_id, 4, 4)
        .await
        .expect_err("EventStore must fail closed on entity_revision mismatch");
    assert!(
        matches!(err, EventStoreError::CorruptData(_)),
        "expected CorruptData on revision mismatch, got {err:?}"
    );

    pool.close().await;
}

#[tokio::test]
async fn tampered_v5_schema_objects_fail_closed_in_migrations_and_startup() {
    let dir = TestDir::new("tamper");

    let cases: &[(&str, &str)] = &[
        (
            "dropped bot_versions immutability trigger",
            "DROP TRIGGER bot_versions_immutable_update;",
        ),
        (
            "dropped approvals index",
            "DROP INDEX approvals_owner_status_idx;",
        ),
        (
            "dropped runtime_audit_records table",
            "DROP TABLE runtime_audit_records;",
        ),
        (
            "weakened bot_versions_immutable_update trigger",
            "DROP TRIGGER bot_versions_immutable_update;
             CREATE TRIGGER bot_versions_immutable_update
             BEFORE UPDATE ON bot_versions
             WHEN 1 = 0
             BEGIN
                 SELECT 1;
             END;",
        ),
        (
            "tampered v5 migration checksum",
            "UPDATE terminalq_schema_migrations SET checksum = zeroblob(32) WHERE version = 5;",
        ),
        (
            "extra undeclared runtime table",
            "CREATE TABLE shadow_tokens (id TEXT PRIMARY KEY);",
        ),
    ];

    for (idx, (label, tamper_sql)) in cases.iter().enumerate() {
        let path = dir.path().join(format!("tampered-{idx}.sqlite3"));
        let init_pool = startup::open_local(&path, false)
            .await
            .expect("initialize clean v5 store");
        init_pool.close().await;

        let pool = connect(&path, false).await;
        sqlx::raw_sql(tamper_sql)
            .execute(&pool)
            .await
            .expect("apply tamper sql");
        // Checkpoint and switch to rollback journal so no WAL sidecars exist before rejection checks.
        sqlx::query("PRAGMA journal_mode = DELETE")
            .execute(&pool)
            .await
            .expect("switch tampered store to DELETE journal mode");

        let inspect_err = migrations::inspect(&pool)
            .await
            .expect_err(&format!("migrations::inspect must reject {label}"));
        assert!(
            matches!(inspect_err, MigrationError::IncompatibleSchema { .. }),
            "expected IncompatibleSchema for {label}, got {inspect_err:?}"
        );
        let migrate_err = migrations::migrate(&pool)
            .await
            .expect_err(&format!("migrations::migrate must reject {label}"));
        assert!(
            matches!(migrate_err, MigrationError::IncompatibleSchema { .. }),
            "expected IncompatibleSchema from migrate for {label}, got {migrate_err:?}"
        );
        pool.close().await;

        let before_bytes = std::fs::read(&path).expect("read tampered store bytes before open");
        let wal_path = PathBuf::from(format!("{}-wal", path.display()));
        assert!(
            !wal_path.exists(),
            "wal sidecar must not exist before startup::open_local for {label}"
        );

        assert!(
            startup::open_local(&path, false).await.is_err(),
            "startup::open_local must reject {label}"
        );
        let after_bytes = std::fs::read(&path).expect("read tampered store bytes after open");
        assert_eq!(
            before_bytes, after_bytes,
            "startup::open_local must not mutate tampered database bytes for {label}"
        );
        assert!(
            !wal_path.exists(),
            "startup::open_local must not leave a -wal sidecar on tampered store for {label}"
        );
    }
}
