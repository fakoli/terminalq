//! TDD verification suite for `terminalq-04-memory-services:T404`:
//! - Consolidated additive SQLite WAL migration `0040_privacy_services_memory.sql` (v5 -> v6)
//! - Fail-closed schema validation in `migrations.rs` and `startup.rs`
//! - Owner-scoped read-only `ServiceBindingStore` persistence, zero auto-grants,
//!   credential-free SQLite storage, optimistic concurrency (`expected_revision`),
//!   and `PolicyService` intersectional authorization (`R003`, `R004`, `R005`).

#![forbid(unsafe_code)]

use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use terminalq_domain::bot::BotId;
use terminalq_domain::bot_run::BotRunId;
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::ids::Revision;
use terminalq_domain::policy::{
    BotActionAttribution, CallerIdentity, CallerResolutionInput, OperationKind, PolicyDenialReason,
    PolicyMode, PolicyOutcome, PolicyService, PrincipalRole, ProtectedSurface, ResolvedCaller,
};
use terminalq_domain::room::RoomId;
use terminalq_store::service_bindings::{
    ConnectServiceBindingRequest, PrivacyConflictCode, ProcessingDestinationWire,
    RevokeServiceBindingRequest, ServiceActivityOutcome, ServiceBindingError, ServiceBindingScope,
    ServiceBindingStore, ServiceConnectionStatus, ServiceInvocationRequest,
    ServiceProcessingPolicy, ServiceProviderKind, UpdateServiceBindingRequest, VaultStatus,
};
use terminalq_store::{STORE_SCHEMA_VERSION, migrations, startup};

const INITIAL_SQL: &str = include_str!("../migrations/0001_initial.sql");
const PREFERENCES_SQL: &str = include_str!("../migrations/0002_preferences.sql");
const VERSIONED_SQL: &str = include_str!("../schema/0002_versioned_migrations.sql");
const DISPATCH_SQL: &str = include_str!("../migrations/0003_event_dispatch_cursors.sql");
const ROOMS_SQL: &str = include_str!("../migrations/0004_rooms_multi_bot.sql");
const RUNTIME_SQL: &str = include_str!("../migrations/0005_runtime_schema.sql");
const PRIVACY_SQL: &str = include_str!("../migrations/0040_privacy_services_memory.sql");

static NEXT_DIR: AtomicU64 = AtomicU64::new(1);

struct TestDir {
    path: PathBuf,
}

impl TestDir {
    fn new(label: &str) -> Self {
        let seq = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "terminalq-t404-{label}-{}-{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create test scratch dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

async fn connect(path: &Path, create_if_missing: bool) -> SqlitePool {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(create_if_missing)
        .foreign_keys(true)
        .journal_mode(SqliteJournalMode::Wal);
    SqlitePoolOptions::new()
        .max_connections(2)
        .connect_with(options)
        .await
        .expect("connect sqlite test pool")
}

async fn seed_v5_store_via_migrations(path: &Path) -> Vec<(i64, String, Vec<u8>)> {
    let pool = connect(path, true).await;
    for sql in [
        INITIAL_SQL,
        PREFERENCES_SQL,
        VERSIONED_SQL,
        DISPATCH_SQL,
        ROOMS_SQL,
        RUNTIME_SQL,
    ] {
        sqlx::raw_sql(sql)
            .execute(&pool)
            .await
            .expect("apply v1-v5 sql");
    }

    let mut expected_rows = Vec::new();
    for (version, name, sql) in [
        (1_i64, "initial", INITIAL_SQL),
        (2_i64, "versioned_migrations", VERSIONED_SQL),
        (3_i64, "event_dispatch_cursors", DISPATCH_SQL),
        (4_i64, "rooms_multi_bot", ROOMS_SQL),
        (5_i64, "runtime_schema", RUNTIME_SQL),
    ] {
        let checksum = Sha256::digest(sql.as_bytes()).to_vec();
        sqlx::query(
            "INSERT INTO terminalq_schema_migrations (version, name, checksum) VALUES (?, ?, ?)",
        )
        .bind(version)
        .bind(name)
        .bind(&checksum)
        .execute(&pool)
        .await
        .expect("seed v1-v5 ledger");
        expected_rows.push((version, name.to_owned(), checksum));
    }
    sqlx::query("PRAGMA user_version = 5")
        .execute(&pool)
        .await
        .expect("set user_version = 5");

    // Seed foundation, v4 rooms (persistent + temporary) and v5 runtime rows.
    sqlx::query(
        "INSERT INTO principals (id, kind, display_name, created_at)
         VALUES ('prn_owner_human', 'human', 'Demo Owner', '2026-01-10T09:00:00Z'),
                ('prn_risk_bot', 'bot', 'VIGIL', '2026-01-10T09:00:00Z')",
    )
    .execute(&pool)
    .await
    .expect("seed principals");
    sqlx::query(
        "INSERT INTO rooms (id, owner_principal_id, title, created_at)
         VALUES ('room_night_wire', 'prn_owner_human', 'Night Wire', '2026-01-10T09:00:00Z'),
                ('room_temp_01', 'prn_owner_human', 'Temp Check', '2026-01-10T09:05:00Z')",
    )
    .execute(&pool)
    .await
    .expect("seed rooms");
    sqlx::query(
        "UPDATE room_settings
         SET room_kind = 'temporary', durable_memory_enabled = 0, backup_excluded = 1,
             expires_at = '2026-01-11T09:05:00Z', updated_at = '2026-01-10T09:05:00Z'
         WHERE room_id = 'room_temp_01'",
    )
    .execute(&pool)
    .await
    .expect("mark temp room");
    sqlx::query(
        "INSERT INTO resources (id, owner_principal_id, room_id, created_at)
         VALUES ('sub_seed', NULL, 'room_night_wire', '2026-01-10T09:00:00Z')",
    )
    .execute(&pool)
    .await
    .expect("seed resource");
    sqlx::query(
        "INSERT INTO room_mutation_heads (room_id, revision, last_event_sequence)
         VALUES ('room_night_wire', 1, 1)",
    )
    .execute(&pool)
    .await
    .expect("seed mutation head");
    sqlx::query(
        "UPDATE durable_event_retention_floors
         SET first_retained_sequence = 1
         WHERE room_id = 'room_night_wire'",
    )
    .execute(&pool)
    .await
    .expect("align retention floor with seeded durable event");
    sqlx::query(
        "INSERT INTO durable_events (
             event_id, room_id, room_sequence, event_type, entity_id, entity_revision,
             cause_kind, actor_principal_id, occurred_at, payload_json
         ) VALUES (
             'evt_v5_seed.0001', 'room_night_wire', 1, 'submission.filing', 'sub_seed', 1,
             'submission', 'prn_owner_human', '2026-01-10T09:01:00Z', '{}'
         )",
    )
    .execute(&pool)
    .await
    .expect("seed durable event");
    sqlx::query(
        "INSERT INTO bots (
             bot_id, principal_id, operator_principal_id, status, current_version,
             revision, created_at, updated_at, disabled_at
         ) VALUES (
             'bot_risk_desk', 'prn_risk_bot', 'prn_owner_human', 'active', 1,
             1, '2026-01-10T09:00:00Z', '2026-01-10T09:00:00Z', NULL
         )",
    )
    .execute(&pool)
    .await
    .expect("seed v5 bot");

    pool.close().await;
    expected_rows
}

fn resolve_human(mode: PolicyMode, id: &str, name: &str, role: PrincipalRole) -> ResolvedCaller {
    let principal = Principal::new(
        PrincipalId::parse(id).expect("principal id"),
        PrincipalKind::Human,
        name,
    )
    .expect("human principal");
    let identity = CallerIdentity::authenticated_human(principal, format!("sess_{id}"), role)
        .expect("human caller identity");
    let policy = PolicyService::new(mode);
    let (resolved, _) = policy
        .resolve_caller(CallerResolutionInput {
            authenticated_session: Some(identity),
            client_supplied_principal_ids: &[],
            surface: ProtectedSurface::Rest,
            operation: OperationKind::Read,
            policy_revision: Revision::new(1).unwrap(),
            timestamp_epoch_ms: 1_768_480_000_000,
        })
        .expect("resolve human caller");
    resolved
}

fn resolve_bot(
    mode: PolicyMode,
    bot_principal_id: &str,
    bot_id: &str,
    initiating_user_id: &str,
    room_id: &str,
    run_id: &str,
) -> ResolvedCaller {
    let bot_principal = Principal::new(
        PrincipalId::parse(bot_principal_id).expect("bot principal id"),
        PrincipalKind::Bot,
        "VIGIL",
    )
    .expect("bot principal");
    let user_principal = Principal::new(
        PrincipalId::parse(initiating_user_id).expect("user principal id"),
        PrincipalKind::Human,
        "Demo Owner",
    )
    .expect("human principal");
    let attribution = BotActionAttribution::new(
        bot_principal,
        BotId::parse(bot_id).expect("bot id"),
        user_principal,
        format!("sess_{initiating_user_id}"),
        PrincipalRole::Owner,
        RoomId::parse(room_id).expect("room id"),
        BotRunId::parse(run_id).expect("run id"),
    )
    .expect("bot attribution");
    let policy = PolicyService::new(mode);
    let (resolved, _) = policy
        .resolve_caller(CallerResolutionInput {
            authenticated_session: Some(CallerIdentity::bot_action(attribution)),
            client_supplied_principal_ids: &[],
            surface: ProtectedSurface::ToolResult,
            operation: OperationKind::ExecuteService,
            policy_revision: Revision::new(1).unwrap(),
            timestamp_epoch_ms: 1_768_480_000_000,
        })
        .expect("resolve bot caller");
    resolved
}

fn scopes_set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

#[tokio::test]
async fn fresh_store_and_v5_upgrade_install_v6_privacy_schema_preserving_data_and_checksums() {
    const { assert!(STORE_SCHEMA_VERSION >= 6) };
    let dir = TestDir::new("upgrade");

    // 1. Fresh store via migrations::migrate advances 0 -> latest cleanly and is idempotent.
    let fresh_path = dir.path().join("fresh.sqlite3");
    let fresh_pool = connect(&fresh_path, true).await;
    let report = migrations::migrate(&fresh_pool)
        .await
        .expect("migrate fresh store to latest");
    assert_eq!(report.from_version, 0);
    assert_eq!(report.to_version, STORE_SCHEMA_VERSION);
    assert_eq!(
        report.applied_versions,
        (1..=STORE_SCHEMA_VERSION).collect::<Vec<_>>()
    );
    let repeat = migrations::migrate(&fresh_pool)
        .await
        .expect("repeat migration must be idempotent");
    assert_eq!(repeat.from_version, STORE_SCHEMA_VERSION);
    assert_eq!(repeat.to_version, STORE_SCHEMA_VERSION);
    assert!(repeat.applied_versions.is_empty());
    fresh_pool.close().await;

    // 2. Fresh store via startup::open_local initializes latest + sequential ledgers + default privacy policy.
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
    let nw_policy: (String, i64, i64, i64) = sqlx::query_as(
        "SELECT memory_capture_mode, allow_service_invocations, default_disclosure_requires_approval, paid_ai_disabled_in_v1
         FROM room_privacy_policies WHERE room_id = 'room_night_wire'",
    )
    .fetch_one(&startup_pool)
    .await
    .expect("default night wire privacy policy");
    assert_eq!(nw_policy, ("explicit_only".to_owned(), 0, 1, 1));
    startup_pool.close().await;

    // 3. Supported v5 -> v6 upgrade via migrations::migrate preserves all v1-v5 data and checksums.
    let v5_path = dir.path().join("upgrade-v5.sqlite3");
    let expected_v1_to_v5 = seed_v5_store_via_migrations(&v5_path).await;

    let v5_pool = connect(&v5_path, false).await;
    assert_eq!(
        migrations::inspect(&v5_pool)
            .await
            .expect("inspect v5 store before upgrade")
            .version,
        5
    );
    let upgrade = migrations::migrate(&v5_pool)
        .await
        .expect("upgrade v5 -> latest");
    assert_eq!(upgrade.from_version, 5);
    assert_eq!(upgrade.to_version, STORE_SCHEMA_VERSION);
    assert_eq!(
        upgrade.applied_versions,
        (6..=STORE_SCHEMA_VERSION).collect::<Vec<_>>()
    );

    let ledger_rows: Vec<(i64, String, Vec<u8>)> = sqlx::query_as(
        "SELECT version, name, checksum FROM terminalq_schema_migrations ORDER BY version",
    )
    .fetch_all(&v5_pool)
    .await
    .expect("read ledger");
    assert_eq!(ledger_rows.len(), STORE_SCHEMA_VERSION as usize);
    assert_eq!(&ledger_rows[..5], expected_v1_to_v5.as_slice());
    assert_eq!(ledger_rows[5].0, 6);
    assert_eq!(ledger_rows[5].1, "privacy_services_memory");
    assert_eq!(
        ledger_rows[5].2,
        Sha256::digest(PRIVACY_SQL.as_bytes()).to_vec()
    );

    // Existing v1-v5 rows survive untouched.
    let preserved_event: String =
        sqlx::query_scalar("SELECT event_id FROM durable_events WHERE room_id = 'room_night_wire'")
            .fetch_one(&v5_pool)
            .await
            .expect("preserved durable event");
    assert_eq!(preserved_event, "evt_v5_seed.0001");
    let preserved_bot: String =
        sqlx::query_scalar("SELECT principal_id FROM bots WHERE bot_id = 'bot_risk_desk'")
            .fetch_one(&v5_pool)
            .await
            .expect("preserved v5 bot");
    assert_eq!(preserved_bot, "prn_risk_bot");

    // Backfilled temporary-room privacy policy disables durable memory capture by default.
    let temp_capture_mode: String = sqlx::query_scalar(
        "SELECT memory_capture_mode FROM room_privacy_policies WHERE room_id = 'room_temp_01'",
    )
    .fetch_one(&v5_pool)
    .await
    .expect("backfilled temp room privacy policy");
    assert_eq!(temp_capture_mode, "disabled");

    startup::ensure_managed_store_ready(&v5_pool, false)
        .await
        .expect("startup validation accepts migrated v6 store");
    v5_pool.close().await;

    // 4. Managed v5 store (with _sqlx_migrations 1..=5) upgrades cleanly via startup::open_local.
    let ref_path = dir.path().join("sqlx-ref.sqlite3");
    let ref_pool = startup::open_local(&ref_path, false)
        .await
        .expect("reference store for v1-v5 sqlx checksums");
    let sqlx_v1_v5: Vec<(i64, String, Vec<u8>)> = sqlx::query_as(
        "SELECT version, description, checksum FROM _sqlx_migrations WHERE version <= 5 ORDER BY version",
    )
    .fetch_all(&ref_pool)
    .await
    .expect("read v1-v5 sqlx rows");
    ref_pool.close().await;

    let managed_v5_path = dir.path().join("managed-v5.sqlite3");
    let _ = seed_v5_store_via_migrations(&managed_v5_path).await;
    let managed_v5_pool = connect(&managed_v5_path, false).await;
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
    .execute(&managed_v5_pool)
    .await
    .expect("create _sqlx_migrations on v5 fixture");
    for (version, description, checksum) in sqlx_v1_v5 {
        sqlx::query(
            "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time)
             VALUES (?, ?, TRUE, ?, 0)",
        )
        .bind(version)
        .bind(description)
        .bind(checksum)
        .execute(&managed_v5_pool)
        .await
        .expect("insert v1-v5 sqlx row");
    }
    managed_v5_pool.close().await;

    let opened_v6 = startup::open_local(&managed_v5_path, false)
        .await
        .expect("startup::open_local upgrades managed v5 -> v6");
    let user_version: i64 = sqlx::query_scalar("PRAGMA user_version")
        .fetch_one(&opened_v6)
        .await
        .expect("read user_version");
    assert_eq!(user_version, i64::from(STORE_SCHEMA_VERSION));
    let upgraded_sqlx_versions: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&opened_v6)
            .await
            .expect("read upgraded _sqlx_migrations");
    assert_eq!(
        upgraded_sqlx_versions,
        (1..=i64::from(STORE_SCHEMA_VERSION)).collect::<Vec<_>>()
    );
    opened_v6.close().await;
}

#[tokio::test]
async fn tampered_or_partial_v6_schema_objects_fail_closed_in_migrations_and_startup() {
    let dir = TestDir::new("tamper");
    let cases: &[(&str, &str)] = &[
        ("missing-fts5-table", "DROP TABLE memories_fts;"),
        (
            "missing-deletion-links-table",
            "DROP TABLE deletion_dependency_links;",
        ),
        (
            "missing-v6-index",
            "DROP INDEX service_bindings_owner_status_idx;",
        ),
        (
            "missing-bot-non-upgrade-trigger",
            "DROP TRIGGER memories_enforce_no_bot_upgrade_or_promotion_update;",
        ),
        (
            "redefined-service-binding-trigger",
            "DROP TRIGGER service_bindings_validate_insert;
             CREATE TRIGGER service_bindings_validate_insert BEFORE INSERT ON service_bindings
             BEGIN SELECT 1; END;",
        ),
        (
            "tampered-v6-checksum",
            "UPDATE terminalq_schema_migrations
             SET checksum = X'deadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef'
             WHERE version = 6;",
        ),
    ];

    for (label, tamper_sql) in cases {
        let path = dir.path().join(format!("{label}.sqlite3"));
        let pool = startup::open_local(&path, true)
            .await
            .expect("initialize valid v6 store");
        sqlx::raw_sql(tamper_sql)
            .execute(&pool)
            .await
            .unwrap_or_else(|err| panic!("apply tamper fixture {label}: {err}"));

        assert!(
            migrations::inspect(&pool).await.is_err(),
            "migrations::inspect must reject tampered v6 fixture: {label}"
        );
        assert!(
            migrations::migrate(&pool).await.is_err(),
            "migrations::migrate must reject tampered v6 fixture: {label}"
        );
        pool.close().await;

        assert!(
            startup::open_local(&path, false).await.is_err(),
            "startup::open_local must reject tampered v6 fixture: {label}"
        );
    }
}

#[tokio::test]
async fn v6_database_invariants_enforce_fts5_sync_bot_memory_guards_disclosure_decider_and_audit() {
    let dir = TestDir::new("db-invariants");
    let path = dir.path().join("invariants.sqlite3");
    let pool = startup::open_local(&path, true)
        .await
        .expect("open v6 store");

    sqlx::query(
        "INSERT INTO principals (id, kind, display_name, created_at)
         VALUES ('prn_risk_bot', 'bot', 'VIGIL', '2026-01-10T09:00:00Z')",
    )
    .execute(&pool)
    .await
    .expect("seed bot principal");

    // 1. Bot cannot insert a confirmed memory directly.
    assert!(
        sqlx::query(
            "INSERT INTO memories (
                 memory_id, owner_principal_id, subject, content, scope, visibility,
                 author_principal_id, capture_method, confidence, confirmation_status,
                 status, excluded_from_recall, version, revision, policy_version,
                 created_at, updated_at, updated_by_principal_id
             ) VALUES (
                 'mem_bot_bad', 'prn_owner_human', 'Bad', 'Sneaky confirmed claim',
                 'user_private', 'owner_private', 'prn_risk_bot', 'explicit_user_save',
                 0.9, 'confirmed', 'active', 0, 1, 1, 1,
                 '2026-01-10T09:00:00Z', '2026-01-10T09:00:00Z', 'prn_risk_bot'
             )"
        )
        .execute(&pool)
        .await
        .is_err(),
        "bot must not insert confirmed memory"
    );

    // 2. Bot-inferred memory inserts cleanly and indexes into memories_fts.
    sqlx::query(
        "INSERT INTO memories (
             memory_id, owner_principal_id, subject, content, scope, visibility,
             author_principal_id, capture_method, confidence, confirmation_status,
             status, excluded_from_recall, version, revision, policy_version,
             bot_id, created_at, updated_at, updated_by_principal_id
         ) VALUES (
             'mem_inf_01', 'prn_owner_human', 'Liquidity cap',
             'Flag holdings under five trading sessions runway', 'user_bot', 'owner_private',
             'prn_risk_bot', 'bot_inferred', 0.75, 'inferred', 'active', 0, 1, 1, 1,
             'bot_risk_desk', '2026-01-10T09:00:00Z', '2026-01-10T09:00:00Z', 'prn_risk_bot'
         )",
    )
    .execute(&pool)
    .await
    .expect("insert bot-inferred memory");

    let fts_hits: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM memories_fts WHERE memories_fts MATCH 'runway'")
            .fetch_one(&pool)
            .await
            .expect("query memories_fts");
    assert_eq!(fts_hits, 1);

    // 3. Bot cannot upgrade inferred -> confirmed or promote user_bot -> room_bot.
    assert!(
        sqlx::query(
            "UPDATE memories
             SET confirmation_status = 'confirmed', revision = 2,
                 updated_at = '2026-01-10T09:01:00Z', updated_by_principal_id = 'prn_risk_bot'
             WHERE memory_id = 'mem_inf_01'"
        )
        .execute(&pool)
        .await
        .is_err(),
        "bot must not upgrade inferred memory to confirmed"
    );
    assert!(
        sqlx::query(
            "UPDATE memories
             SET scope = 'room_bot', visibility = 'room_shared', room_id = 'room_night_wire',
                 revision = 2, updated_at = '2026-01-10T09:01:00Z',
                 updated_by_principal_id = 'prn_risk_bot'
             WHERE memory_id = 'mem_inf_01'"
        )
        .execute(&pool)
        .await
        .is_err(),
        "bot must not promote private memory to shared room scope"
    );

    // 4. Owner confirms and later forgets -> immediately purged from FTS5 without corruption.
    sqlx::query(
        "UPDATE memories
         SET confirmation_status = 'confirmed', revision = 2,
             updated_at = '2026-01-10T09:02:00Z', updated_by_principal_id = 'prn_owner_human'
         WHERE memory_id = 'mem_inf_01'",
    )
    .execute(&pool)
    .await
    .expect("human owner may confirm inferred memory");

    sqlx::query(
        "UPDATE memories
         SET status = 'forgetting', visibility = 'deleted', revision = 3,
             updated_at = '2026-01-10T09:03:00Z', updated_by_principal_id = 'prn_owner_human'
         WHERE memory_id = 'mem_inf_01'",
    )
    .execute(&pool)
    .await
    .expect("transition memory to forgetting");
    let fts_after_forget: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM memories_fts WHERE memories_fts MATCH 'runway'")
            .fetch_one(&pool)
            .await
            .expect("query memories_fts after forget");
    assert_eq!(
        fts_after_forget, 0,
        "forgetting must remove memory from FTS5 immediately"
    );

    sqlx::query(
        "UPDATE memories
         SET status = 'forgotten', revision = 4,
             updated_at = '2026-01-10T09:04:00Z', updated_by_principal_id = 'prn_owner_human'
         WHERE memory_id = 'mem_inf_01'",
    )
    .execute(&pool)
    .await
    .expect("forgetting -> forgotten must not double-delete from FTS5");
    sqlx::query("DELETE FROM memories WHERE memory_id = 'mem_inf_01'")
        .execute(&pool)
        .await
        .expect("purging forgotten memory must not corrupt FTS5");

    // 5. Disclosure proposal: bot cannot self-approve; human owner can approve once.
    let digest = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    sqlx::query(
        "INSERT INTO disclosure_proposals (
             disclosure_id, owner_principal_id, requester_bot_id, requester_display_name,
             initiating_principal_id, source_binding_id, source_run_id, destination_room_id,
             audience_scope, proposed_summary, content_sha256, non_recallable_notice,
             processing_destination_json, policy_version, status, revision, expires_at,
             created_at, updated_at
         ) VALUES (
             'dsc_001', 'prn_owner_human', 'bot_risk_desk', 'VIGIL',
             'prn_owner_human', NULL, 'run_001', 'room_night_wire',
             'room_members', 'Concentration is below 12%.', ?, 'Shared disclosures cannot be recalled.',
             '{\"kind\":\"local\",\"endpoint_id\":\"local_anvil\"}', 1, 'pending', 1,
             '2026-01-11T09:00:00Z', '2026-01-10T09:00:00Z', '2026-01-10T09:00:00Z'
         )",
    )
    .bind(digest)
    .execute(&pool)
    .await
    .expect("insert pending disclosure proposal");

    assert!(
        sqlx::query(
            "UPDATE disclosure_proposals
             SET status = 'approved', decision = 'approve_once',
                 decider_principal_id = 'prn_risk_bot', non_recallable_acknowledged = 1,
                 decided_at = '2026-01-10T09:01:00Z', revision = 2,
                 updated_at = '2026-01-10T09:01:00Z'
             WHERE disclosure_id = 'dsc_001'"
        )
        .execute(&pool)
        .await
        .is_err(),
        "bot must not self-approve disclosure proposal"
    );

    // 6. Recall audit is strictly append-only.
    sqlx::query(
        "INSERT INTO memory_recall_audit (
             recall_id, memory_id, owner_principal_id, memory_version,
             consuming_bot_id, execution_id, room_id, authorization_outcome,
             policy_version, recalled_at
         ) VALUES (
             'rec_001', 'mem_inf_01', 'prn_owner_human', 1,
             'bot_risk_desk', 'run_001', 'room_night_wire', 'allowed',
             1, '2026-01-10T09:00:30Z'
         )",
    )
    .execute(&pool)
    .await
    .expect("insert recall audit");
    assert!(
        sqlx::query("DELETE FROM memory_recall_audit WHERE recall_id = 'rec_001'")
            .execute(&pool)
            .await
            .is_err(),
        "recall audit rows must be append-only"
    );

    pool.close().await;
}

#[tokio::test]
async fn connect_read_only_services_zero_auto_grants_rejects_write_scopes_and_raw_credentials() {
    let dir = TestDir::new("connect");
    let path = dir.path().join("services.sqlite3");
    let pool = startup::open_local(&path, true)
        .await
        .expect("open v6 store");

    let store = ServiceBindingStore::new(pool.clone(), PolicyMode::Synthetic);
    let owner = resolve_human(
        PolicyMode::Synthetic,
        "prn_owner_human",
        "Demo Owner",
        PrincipalRole::Owner,
    );

    // 1. Connect portfolio, watchlist and market_data bindings — all read-only with zero auto grants.
    let portfolio = store
        .connect(
            &owner,
            ConnectServiceBindingRequest {
                binding_id: "bnd_portfolio_001".to_owned(),
                provider: ServiceProviderKind::Portfolio,
                account_ref: "synth-acct-core-01".to_owned(),
                account_label: "Synthetic Core Portfolio (Read-Only)".to_owned(),
                granted_scopes: vec![
                    "portfolio:read".to_owned(),
                    "portfolio:positions:read".to_owned(),
                    "portfolio:balances:read".to_owned(),
                ],
                vault_ref: "vlt_synth_portfolio_001".to_owned(),
                vault_status: VaultStatus::Available,
                processing_policy: None,
                expires_at: Some("2026-06-15T14:00:00Z".to_owned()),
                now: "2026-01-10T09:10:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_480_000_000,
            },
        )
        .await
        .expect("connect read-only portfolio");

    assert_eq!(portfolio.owner_principal_id, "prn_owner_human");
    assert_eq!(portfolio.provider, ServiceProviderKind::Portfolio);
    assert_eq!(portfolio.account_ref, "synth-acct-core-01");
    assert!(portfolio.read_only);
    assert_eq!(portfolio.status, ServiceConnectionStatus::Connected);
    assert_eq!(portfolio.vault_ref.as_str(), "vlt_synth_portfolio_001");
    assert_eq!(portfolio.vault_status, VaultStatus::Available);
    assert_eq!(portfolio.revision, 1);
    assert_eq!(portfolio.policy_version, 1);
    assert!(
        portfolio.permitted_bot_ids.is_empty(),
        "connecting a service must grant zero bots automatically"
    );
    assert!(
        portfolio.permitted_room_ids.is_empty(),
        "connecting a service must grant zero rooms automatically"
    );

    let watchlist = store
        .connect(
            &owner,
            ConnectServiceBindingRequest {
                binding_id: "bnd_watchlist_001".to_owned(),
                provider: ServiceProviderKind::Watchlist,
                account_ref: "synth-watch-01".to_owned(),
                account_label: "Synthetic Watchlist".to_owned(),
                granted_scopes: vec!["watchlist:read".to_owned()],
                vault_ref: "vlt_synth_watchlist_001".to_owned(),
                vault_status: VaultStatus::Available,
                processing_policy: None,
                expires_at: None,
                now: "2026-01-10T09:11:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_480_001_000,
            },
        )
        .await
        .expect("connect watchlist");
    assert!(watchlist.permitted_bot_ids.is_empty());
    assert!(watchlist.permitted_room_ids.is_empty());

    let market_data = store
        .connect(
            &owner,
            ConnectServiceBindingRequest {
                binding_id: "bnd_market_001".to_owned(),
                provider: ServiceProviderKind::MarketData,
                account_ref: "synth-mkt-01".to_owned(),
                account_label: "Synthetic Market Data".to_owned(),
                granted_scopes: vec!["market_data:read".to_owned()],
                vault_ref: "vlt_synth_market_001".to_owned(),
                vault_status: VaultStatus::Unavailable,
                processing_policy: None,
                expires_at: None,
                now: "2026-01-10T09:12:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_480_002_000,
            },
        )
        .await
        .expect("connect unavailable market_data");
    assert_eq!(market_data.status, ServiceConnectionStatus::Unavailable);
    assert_eq!(market_data.vault_status, VaultStatus::Unavailable);

    let bot_grant_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM service_binding_bot_grants")
            .fetch_one(&pool)
            .await
            .expect("count bot grants");
    let room_grant_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM service_binding_room_grants")
            .fetch_one(&pool)
            .await
            .expect("count room grants");
    assert_eq!(bot_grant_count, 0);
    assert_eq!(room_grant_count, 0);

    // 2. Reject trading/order/write scopes and cross-provider scopes.
    for forbidden_scope in [
        "trade:execute",
        "order:place",
        "portfolio:write",
        "portfolio:modify",
        "money:transfer",
        "trade.execute_order",
        "watchlist:read", // mismatched for portfolio provider
    ] {
        let err = store
            .connect(
                &owner,
                ConnectServiceBindingRequest {
                    binding_id: "bnd_bad_scope".to_owned(),
                    provider: ServiceProviderKind::Portfolio,
                    account_ref: "synth-bad-01".to_owned(),
                    account_label: "Bad Scope".to_owned(),
                    granted_scopes: vec![forbidden_scope.to_owned()],
                    vault_ref: "vlt_synth_bad_scope".to_owned(),
                    vault_status: VaultStatus::Available,
                    processing_policy: None,
                    expires_at: None,
                    now: "2026-01-10T09:13:00Z".to_owned(),
                    timestamp_epoch_ms: 1_768_480_003_000,
                },
            )
            .await
            .expect_err("forbidden or mismatched scope must be rejected");
        assert!(
            matches!(err, ServiceBindingError::Validation(_)),
            "scope {forbidden_scope} must fail validation: {err}"
        );
    }

    // 3. Reject raw credential canary values in vault_ref, account_ref and account_label.
    let canary = "sk-livecanary9988776655";
    for (vault_ref, account_ref, account_label) in [
        (canary, "synth-safe-01", "Safe Label"),
        ("vlt_secret_token_leak", "synth-safe-01", "Safe Label"),
        ("vlt_../escape", "synth-safe-01", "Safe Label"),
        ("vlt_safe_01", canary, "Safe Label"),
        (
            "vlt_safe_01",
            "synth-safe-01",
            "API key sk-livecanary9988776655",
        ),
    ] {
        let err = store
            .connect(
                &owner,
                ConnectServiceBindingRequest {
                    binding_id: "bnd_canary_01".to_owned(),
                    provider: ServiceProviderKind::Portfolio,
                    account_ref: account_ref.to_owned(),
                    account_label: account_label.to_owned(),
                    granted_scopes: vec!["portfolio:read".to_owned()],
                    vault_ref: vault_ref.to_owned(),
                    vault_status: VaultStatus::Available,
                    processing_policy: None,
                    expires_at: None,
                    now: "2026-01-10T09:14:00Z".to_owned(),
                    timestamp_epoch_ms: 1_768_480_004_000,
                },
            )
            .await
            .expect_err("raw credential canary must be rejected");
        assert!(
            !err.to_string().contains(canary),
            "error message must never echo raw credential canary"
        );
    }

    // 4. Raw SQL trigger also rejects write scopes and credential keywords.
    assert!(
        sqlx::query(
            "INSERT INTO service_bindings (
                 binding_id, owner_principal_id, provider, account_ref, account_label,
                 granted_scopes_json, read_only, status, vault_ref, vault_status,
                 processing_policy_json, policy_version, revision, created_at, updated_at
             ) VALUES (
                 'bnd_raw_bad', 'prn_owner_human', 'portfolio', 'acct-01', 'Raw',
                 '[\"trade:execute\"]', 1, 'connected', 'vlt_raw_bad', 'available',
                 '{}', 1, 1, '2026-01-10T09:00:00Z', '2026-01-10T09:00:00Z'
             )"
        )
        .execute(&pool)
        .await
        .is_err(),
        "SQLite trigger must reject trading scopes even on direct SQL"
    );

    // Confirm zero raw credential canary bytes exist on disk.
    sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
        .execute(&pool)
        .await
        .expect("checkpoint wal");
    pool.close().await;
    let raw_db_bytes = std::fs::read(&path).expect("read sqlite db file");
    assert!(
        !raw_db_bytes
            .windows(canary.len())
            .any(|window| window == canary.as_bytes()),
        "raw credential canary must never appear in SQLite storage"
    );
}

#[tokio::test]
async fn intersectional_authorization_cross_principal_denial_and_optimistic_concurrency() {
    let dir = TestDir::new("authz");
    let path = dir.path().join("authz.sqlite3");
    let pool = startup::open_local(&path, true)
        .await
        .expect("open v6 store");

    // Seed second human principal, second room, and two bot principals.
    sqlx::query(
        "INSERT INTO principals (id, kind, display_name, created_at)
         VALUES ('prn_other_human', 'human', 'Other User', '2026-01-10T09:00:00Z'),
                ('prn_risk_bot', 'bot', 'VIGIL', '2026-01-10T09:00:00Z'),
                ('prn_ungranted_bot', 'bot', 'UNGRANTED', '2026-01-10T09:00:00Z')",
    )
    .execute(&pool)
    .await
    .expect("seed extra principals");
    sqlx::query(
        "INSERT INTO rooms (id, owner_principal_id, title, created_at)
         VALUES ('room_other', 'prn_other_human', 'Other Room', '2026-01-10T09:00:00Z')",
    )
    .execute(&pool)
    .await
    .expect("seed other room");

    // Enable read-only portfolio service invocations in room_night_wire's privacy policy.
    sqlx::query(
        "UPDATE room_privacy_policies
         SET allow_service_invocations = 1,
             allowed_service_providers_json = '[\"portfolio\"]',
             policy_version = 2,
             updated_by_principal_id = 'prn_owner_human',
             updated_at = '2026-01-10T09:05:00Z'
         WHERE room_id = 'room_night_wire'",
    )
    .execute(&pool)
    .await
    .expect("enable portfolio invocations in room_night_wire");

    let store = ServiceBindingStore::new(pool.clone(), PolicyMode::Live);
    let owner = resolve_human(
        PolicyMode::Live,
        "prn_owner_human",
        "Demo Owner",
        PrincipalRole::Owner,
    );
    let other_human = resolve_human(
        PolicyMode::Live,
        "prn_other_human",
        "Other User",
        PrincipalRole::Owner,
    );
    let vigil_bot = resolve_bot(
        PolicyMode::Live,
        "prn_risk_bot",
        "bot_risk_desk",
        "prn_owner_human",
        "room_night_wire",
        "run_0001",
    );
    let ungranted_bot = resolve_bot(
        PolicyMode::Live,
        "prn_ungranted_bot",
        "bot_ungranted",
        "prn_owner_human",
        "room_night_wire",
        "run_0002",
    );

    // 1. Connect portfolio binding (zero auto-grants).
    let binding = store
        .connect(
            &owner,
            ConnectServiceBindingRequest {
                binding_id: "bnd_portfolio_live".to_owned(),
                provider: ServiceProviderKind::Portfolio,
                account_ref: "acct-owner-private-42".to_owned(),
                account_label: "Owner Private Holdings".to_owned(),
                granted_scopes: vec![
                    "portfolio:positions:read".to_owned(),
                    "portfolio:balances:read".to_owned(),
                ],
                vault_ref: "vlt_live_portfolio_01".to_owned(),
                vault_status: VaultStatus::Available,
                processing_policy: None,
                expires_at: Some("2026-04-01T00:00:00Z".to_owned()),
                now: "2026-01-10T09:10:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_480_010_000,
            },
        )
        .await
        .expect("connect binding");

    // 2. Ungranted bot fails closed immediately after connect.
    let ungranted_err = store
        .authorize_invocation(ServiceInvocationRequest {
            caller: vigil_bot.clone(),
            binding_id: binding.binding_id.clone(),
            room_id: Some(RoomId::parse("room_night_wire").unwrap()),
            initiating_user_scopes: scopes_set(&["portfolio:positions:read"]),
            room_policy_scopes: scopes_set(&["portfolio:positions:read"]),
            bot_grant_scopes: scopes_set(&["portfolio:positions:read"]),
            approval_scopes: scopes_set(&["portfolio:positions:read"]),
            requested_scopes: scopes_set(&["portfolio:positions:read"]),
            approval_granted_by_human: true,
            approval_expired: false,
            expected_policy_version: Revision::new(1).unwrap(),
            policy_revision_matches: true,
            now: "2026-01-10T09:11:00Z".to_owned(),
            timestamp_epoch_ms: 1_768_480_011_000,
        })
        .await
        .expect_err("ungranted bot must be denied");
    match ungranted_err {
        ServiceBindingError::Unauthorized(denial) => {
            assert_eq!(denial.reason, PolicyDenialReason::BotGrantRequired);
            assert_eq!(denial.audit.outcome, PolicyOutcome::Deny);
            assert!(
                !denial
                    .audit
                    .to_redacted_json()
                    .contains("acct-owner-private-42")
            );
            assert!(
                !denial
                    .audit
                    .to_redacted_json()
                    .contains("vlt_live_portfolio_01")
            );
        }
        other => panic!("expected Unauthorized(BotGrantRequired), got {other:?}"),
    }

    // 3. Cross-principal reads & mutations fail closed without identifying previews.
    let cross_get = store
        .get(
            &other_human,
            &binding.binding_id,
            "2026-01-10T09:11:00Z",
            1_768_480_011_000,
        )
        .await
        .expect_err("cross-principal get must fail closed");
    let cross_get_str = format!("{cross_get} {cross_get:?}");
    assert!(!cross_get_str.contains("Owner Private Holdings"));
    assert!(!cross_get_str.contains("acct-owner-private-42"));
    assert!(!cross_get_str.contains("vlt_live_portfolio_01"));
    assert!(matches!(
        cross_get,
        ServiceBindingError::Unauthorized(ref d)
            if d.reason == PolicyDenialReason::CrossPrincipalAccessDenied
    ));

    let other_list = store
        .list_for_owner(&other_human, "2026-01-10T09:11:00Z", 1_768_480_011_000)
        .await
        .expect("list for other principal");
    assert!(
        other_list.is_empty(),
        "other principal must see zero bindings"
    );

    // 4. Stale expected_revision mutation returns Conflict(StaleRevision).
    let stale_err = store
        .update(
            &owner,
            &binding.binding_id,
            UpdateServiceBindingRequest {
                expected_revision: Revision::new(99).unwrap(),
                account_label: Some("Updated Label".to_owned()),
                granted_scopes: None,
                bot_grants: None,
                permitted_bot_ids: None,
                permitted_room_ids: None,
                processing_policy: None,
                expires_at: None,
                vault_status: None,
                renew_binding: false,
                now: "2026-01-10T09:12:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_480_012_000,
            },
        )
        .await
        .expect_err("stale revision must fail with conflict");
    assert!(matches!(
        stale_err,
        ServiceBindingError::Conflict {
            code: PrivacyConflictCode::StaleRevision,
            ..
        }
    ));

    // 5. Explicitly grant bot_risk_desk ONLY `portfolio:positions:read` (narrower than binding!)
    //    and grant `room_night_wire`.
    let mut bot_grants = BTreeMap::new();
    bot_grants.insert(
        BotId::parse("bot_risk_desk").unwrap(),
        vec!["portfolio:positions:read".to_owned()],
    );
    let updated = store
        .update(
            &owner,
            &binding.binding_id,
            UpdateServiceBindingRequest {
                expected_revision: Revision::new(1).unwrap(),
                account_label: None,
                granted_scopes: None,
                bot_grants: Some(bot_grants),
                permitted_bot_ids: None,
                permitted_room_ids: Some(vec![RoomId::parse("room_night_wire").unwrap()]),
                processing_policy: None,
                expires_at: None,
                vault_status: None,
                renew_binding: false,
                now: "2026-01-10T09:13:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_480_013_000,
            },
        )
        .await
        .expect("explicitly grant vigil bot and night wire room");
    assert_eq!(updated.revision, 2);
    assert_eq!(updated.policy_version, 2);
    assert_eq!(updated.permitted_bot_ids, vec!["bot_risk_desk".to_owned()]);
    assert_eq!(
        updated.permitted_room_ids,
        vec!["room_night_wire".to_owned()]
    );
    let current_policy_rev = Revision::new(updated.policy_version).unwrap();

    // 6. Intersectional allow: all 5 factors include `portfolio:positions:read`.
    let grant = store
        .authorize_invocation(ServiceInvocationRequest {
            caller: vigil_bot.clone(),
            binding_id: binding.binding_id.clone(),
            room_id: Some(RoomId::parse("room_night_wire").unwrap()),
            initiating_user_scopes: scopes_set(&[
                "portfolio:positions:read",
                "portfolio:balances:read",
            ]),
            room_policy_scopes: scopes_set(&[
                "portfolio:positions:read",
                "portfolio:balances:read",
            ]),
            bot_grant_scopes: scopes_set(&["portfolio:positions:read", "portfolio:balances:read"]),
            approval_scopes: scopes_set(&["portfolio:positions:read"]),
            requested_scopes: scopes_set(&["portfolio:positions:read"]),
            approval_granted_by_human: true,
            approval_expired: false,
            expected_policy_version: current_policy_rev,
            policy_revision_matches: true,
            now: "2026-01-10T09:14:00Z".to_owned(),
            timestamp_epoch_ms: 1_768_480_014_000,
        })
        .await
        .expect("intersectional invocation must succeed");
    assert_eq!(grant.vault_ref.as_str(), "vlt_live_portfolio_01");
    assert_eq!(
        grant.granted_scopes,
        BTreeSet::from([ServiceBindingScope::PortfolioPositionsRead])
    );
    assert_eq!(
        grant.effective_scopes,
        BTreeSet::from([ServiceBindingScope::PortfolioPositionsRead])
    );
    assert_eq!(grant.audit.outcome, PolicyOutcome::Allow);

    // 7. Delegation never expands: requesting `portfolio:balances:read` (in binding, NOT in bot grant) fails!
    let widened_err = store
        .authorize_invocation(ServiceInvocationRequest {
            caller: vigil_bot.clone(),
            binding_id: binding.binding_id.clone(),
            room_id: Some(RoomId::parse("room_night_wire").unwrap()),
            initiating_user_scopes: scopes_set(&["portfolio:balances:read"]),
            room_policy_scopes: scopes_set(&["portfolio:balances:read"]),
            bot_grant_scopes: scopes_set(&["portfolio:balances:read"]),
            approval_scopes: scopes_set(&["portfolio:balances:read"]),
            requested_scopes: scopes_set(&["portfolio:balances:read"]),
            approval_granted_by_human: true,
            approval_expired: false,
            expected_policy_version: current_policy_rev,
            policy_revision_matches: true,
            now: "2026-01-10T09:15:00Z".to_owned(),
            timestamp_epoch_ms: 1_768_480_015_000,
        })
        .await
        .expect_err("persisted bot grant narrowing must block wider scope");
    assert!(matches!(
        widened_err,
        ServiceBindingError::Unauthorized(ref d)
            if d.reason == PolicyDenialReason::ScopeIntersectionDenied
    ));

    // 8. Different ungranted bot is denied; bot self-approval is denied; stale policy version is denied;
    //    expired binding timestamp is denied; cross-room bot invocation is denied; write scope is denied.
    let other_bot_err = store
        .authorize_invocation(ServiceInvocationRequest {
            caller: ungranted_bot,
            binding_id: binding.binding_id.clone(),
            room_id: Some(RoomId::parse("room_night_wire").unwrap()),
            initiating_user_scopes: scopes_set(&["portfolio:positions:read"]),
            room_policy_scopes: scopes_set(&["portfolio:positions:read"]),
            bot_grant_scopes: scopes_set(&["portfolio:positions:read"]),
            approval_scopes: scopes_set(&["portfolio:positions:read"]),
            requested_scopes: scopes_set(&["portfolio:positions:read"]),
            approval_granted_by_human: true,
            approval_expired: false,
            expected_policy_version: current_policy_rev,
            policy_revision_matches: true,
            now: "2026-01-10T09:16:00Z".to_owned(),
            timestamp_epoch_ms: 1_768_480_016_000,
        })
        .await
        .expect_err("ungranted bot must be denied");
    assert!(matches!(
        other_bot_err,
        ServiceBindingError::Unauthorized(ref d) if d.reason == PolicyDenialReason::BotGrantRequired
    ));

    let no_human_approval = store
        .authorize_invocation(ServiceInvocationRequest {
            caller: vigil_bot.clone(),
            binding_id: binding.binding_id.clone(),
            room_id: Some(RoomId::parse("room_night_wire").unwrap()),
            initiating_user_scopes: scopes_set(&["portfolio:positions:read"]),
            room_policy_scopes: scopes_set(&["portfolio:positions:read"]),
            bot_grant_scopes: scopes_set(&["portfolio:positions:read"]),
            approval_scopes: scopes_set(&["portfolio:positions:read"]),
            requested_scopes: scopes_set(&["portfolio:positions:read"]),
            approval_granted_by_human: false,
            approval_expired: false,
            expected_policy_version: current_policy_rev,
            policy_revision_matches: true,
            now: "2026-01-10T09:16:01Z".to_owned(),
            timestamp_epoch_ms: 1_768_480_016_100,
        })
        .await
        .expect_err("bot self-approval must be denied");
    assert!(matches!(
        no_human_approval,
        ServiceBindingError::Unauthorized(ref d)
            if d.reason == PolicyDenialReason::HumanApprovalRequired
    ));

    let stale_policy = store
        .authorize_invocation(ServiceInvocationRequest {
            caller: vigil_bot.clone(),
            binding_id: binding.binding_id.clone(),
            room_id: Some(RoomId::parse("room_night_wire").unwrap()),
            initiating_user_scopes: scopes_set(&["portfolio:positions:read"]),
            room_policy_scopes: scopes_set(&["portfolio:positions:read"]),
            bot_grant_scopes: scopes_set(&["portfolio:positions:read"]),
            approval_scopes: scopes_set(&["portfolio:positions:read"]),
            requested_scopes: scopes_set(&["portfolio:positions:read"]),
            approval_granted_by_human: true,
            approval_expired: false,
            expected_policy_version: Revision::new(1).unwrap(),
            policy_revision_matches: true,
            now: "2026-01-10T09:16:02Z".to_owned(),
            timestamp_epoch_ms: 1_768_480_016_200,
        })
        .await
        .expect_err("stale policy_version must be denied");
    assert!(matches!(
        stale_policy,
        ServiceBindingError::Unauthorized(ref d)
            if d.reason == PolicyDenialReason::PolicyRevisionMismatch
    ));

    let expired_binding_call = store
        .authorize_invocation(ServiceInvocationRequest {
            caller: vigil_bot.clone(),
            binding_id: binding.binding_id.clone(),
            room_id: Some(RoomId::parse("room_night_wire").unwrap()),
            initiating_user_scopes: scopes_set(&["portfolio:positions:read"]),
            room_policy_scopes: scopes_set(&["portfolio:positions:read"]),
            bot_grant_scopes: scopes_set(&["portfolio:positions:read"]),
            approval_scopes: scopes_set(&["portfolio:positions:read"]),
            requested_scopes: scopes_set(&["portfolio:positions:read"]),
            approval_granted_by_human: true,
            approval_expired: false,
            expected_policy_version: current_policy_rev,
            policy_revision_matches: true,
            now: "2026-05-01T00:00:00Z".to_owned(),
            timestamp_epoch_ms: 1_777_593_600_000,
        })
        .await
        .expect_err("expired binding must fail closed");
    assert!(matches!(
        expired_binding_call,
        ServiceBindingError::Unauthorized(ref d) if d.reason == PolicyDenialReason::ApprovalExpired
    ));

    let cross_room = store
        .authorize_invocation(ServiceInvocationRequest {
            caller: vigil_bot.clone(),
            binding_id: binding.binding_id.clone(),
            room_id: Some(RoomId::parse("room_other").unwrap()),
            initiating_user_scopes: scopes_set(&["portfolio:positions:read"]),
            room_policy_scopes: scopes_set(&["portfolio:positions:read"]),
            bot_grant_scopes: scopes_set(&["portfolio:positions:read"]),
            approval_scopes: scopes_set(&["portfolio:positions:read"]),
            requested_scopes: scopes_set(&["portfolio:positions:read"]),
            approval_granted_by_human: true,
            approval_expired: false,
            expected_policy_version: current_policy_rev,
            policy_revision_matches: true,
            now: "2026-01-10T09:16:03Z".to_owned(),
            timestamp_epoch_ms: 1_768_480_016_300,
        })
        .await
        .expect_err("bot cross-room call must fail closed");
    assert!(matches!(
        cross_room,
        ServiceBindingError::Unauthorized(ref d)
            if d.reason == PolicyDenialReason::BotCrossRoomAccessDenied
    ));

    // 9. Pending disclosure linked to this binding is invalidated on revoke, and subsequent calls fail closed.
    let digest = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    sqlx::query(
        "INSERT INTO disclosure_proposals (
             disclosure_id, owner_principal_id, requester_bot_id, requester_display_name,
             initiating_principal_id, source_binding_id, source_run_id, destination_room_id,
             audience_scope, proposed_summary, content_sha256, non_recallable_notice,
             processing_destination_json, policy_version, status, revision, expires_at,
             created_at, updated_at
         ) VALUES (
             'dsc_linked_01', 'prn_owner_human', 'bot_risk_desk', 'VIGIL',
             'prn_owner_human', 'bnd_portfolio_live', 'run_0001', 'room_night_wire',
             'room_members', 'Derived summary', ?, 'Cannot recall.',
             '{\"kind\":\"local\",\"endpoint_id\":\"local_anvil\"}', 2, 'pending', 1,
             '2026-01-11T09:00:00Z', '2026-01-10T09:15:00Z', '2026-01-10T09:15:00Z'
         )",
    )
    .bind(digest)
    .execute(&pool)
    .await
    .expect("seed linked pending disclosure");

    // Stale revoke revision fails closed.
    let stale_revoke = store
        .revoke(
            &owner,
            &binding.binding_id,
            RevokeServiceBindingRequest {
                expected_revision: Revision::new(1).unwrap(),
                reason: Some("owner disconnect".to_owned()),
                now: "2026-01-10T09:17:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_480_017_000,
            },
        )
        .await
        .expect_err("stale revoke must conflict");
    assert!(matches!(
        stale_revoke,
        ServiceBindingError::Conflict {
            code: PrivacyConflictCode::StaleRevision,
            ..
        }
    ));

    let revoked = store
        .revoke(
            &owner,
            &binding.binding_id,
            RevokeServiceBindingRequest {
                expected_revision: Revision::new(2).unwrap(),
                reason: Some("owner disconnect".to_owned()),
                now: "2026-01-10T09:17:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_480_017_000,
            },
        )
        .await
        .expect("revoke binding");
    assert_eq!(revoked.binding.status, ServiceConnectionStatus::Revoked);
    assert_eq!(revoked.binding.vault_status, VaultStatus::Revoked);
    assert!(revoked.binding.permitted_bot_ids.is_empty());
    assert!(revoked.binding.permitted_room_ids.is_empty());
    assert_eq!(revoked.invalidated_disclosure_count, 1);
    assert_eq!(revoked.revocation_epoch, 2);
    assert_eq!(revoked.policy_version.get(), 3);
    assert!(
        revoked
            .binding
            .recent_activity
            .iter()
            .any(|a| a.outcome == ServiceActivityOutcome::Revoked)
    );

    // Subsequent invocation immediately fails closed with BindingRevoked (or BotGrantRequired).
    let post_revoke = store
        .authorize_invocation(ServiceInvocationRequest {
            caller: owner.clone(),
            binding_id: binding.binding_id.clone(),
            room_id: None,
            initiating_user_scopes: scopes_set(&["portfolio:positions:read"]),
            room_policy_scopes: scopes_set(&["portfolio:positions:read"]),
            bot_grant_scopes: scopes_set(&["portfolio:positions:read"]),
            approval_scopes: scopes_set(&["portfolio:positions:read"]),
            requested_scopes: scopes_set(&["portfolio:positions:read"]),
            approval_granted_by_human: true,
            approval_expired: false,
            expected_policy_version: revoked.policy_version,
            policy_revision_matches: true,
            now: "2026-01-10T09:18:00Z".to_owned(),
            timestamp_epoch_ms: 1_768_480_018_000,
        })
        .await
        .expect_err("revoked binding must block subsequent invocations");
    assert!(matches!(
        post_revoke,
        ServiceBindingError::Unauthorized(ref d) if d.reason == PolicyDenialReason::BindingRevoked
    ));

    pool.close().await;
}

#[tokio::test]
async fn round1_security_and_contract_regressions_fractional_expiry_cross_principal_revoke_roles_and_lifecycle()
 {
    let dir = TestDir::new("r1-regressions");
    let path = dir.path().join("r1.sqlite3");
    let pool = startup::open_local(&path, true)
        .await
        .expect("open v6 store");

    sqlx::query(
        "INSERT INTO principals (id, kind, display_name, created_at)
         VALUES ('prn_other_human', 'human', 'Other User', '2026-01-10T09:00:00Z'),
                ('prn_member_human', 'human', 'Member User', '2026-01-10T09:00:00Z'),
                ('prn_risk_bot', 'bot', 'VIGIL', '2026-01-10T09:00:00Z')",
    )
    .execute(&pool)
    .await
    .expect("seed principals");
    sqlx::query(
        "INSERT INTO rooms (id, owner_principal_id, title, created_at)
         VALUES ('room_other', 'prn_other_human', 'Other Room', '2026-01-10T09:00:00Z')",
    )
    .execute(&pool)
    .await
    .expect("seed other room");
    sqlx::query(
        "INSERT INTO bots (
             bot_id, principal_id, operator_principal_id, status, current_version,
             revision, created_at, updated_at, disabled_at
         ) VALUES (
             'bot_risk_desk', 'prn_risk_bot', 'prn_owner_human', 'active', 1,
             1, '2026-01-10T09:00:00Z', '2026-01-10T09:00:00Z', NULL
         )",
    )
    .execute(&pool)
    .await
    .expect("seed bot catalog entry");
    sqlx::query(
        "UPDATE room_privacy_policies
         SET allow_service_invocations = 1,
             allowed_service_providers_json = '[\"portfolio\"]',
             policy_version = 2,
             updated_by_principal_id = 'prn_owner_human',
             updated_at = '2026-01-10T09:05:00Z'
         WHERE room_id = 'room_night_wire'",
    )
    .execute(&pool)
    .await
    .expect("enable portfolio in room_night_wire");

    let store = ServiceBindingStore::new(pool.clone(), PolicyMode::Synthetic);
    let owner = resolve_human(
        PolicyMode::Synthetic,
        "prn_owner_human",
        "Demo Owner",
        PrincipalRole::Owner,
    );
    let other_human = resolve_human(
        PolicyMode::Synthetic,
        "prn_other_human",
        "Other User",
        PrincipalRole::Owner,
    );
    let member_human = resolve_human(
        PolicyMode::Synthetic,
        "prn_member_human",
        "Member User",
        PrincipalRole::Member,
    );
    let vigil_bot = resolve_bot(
        PolicyMode::Synthetic,
        "prn_risk_bot",
        "bot_risk_desk",
        "prn_owner_human",
        "room_night_wire",
        "run_r1_01",
    );

    // F6: Non-owner human (`Member`/`Reader`) cannot connect a ServiceBinding.
    let member_err = store
        .connect(
            &member_human,
            ConnectServiceBindingRequest {
                binding_id: "bnd_member_denied".to_owned(),
                provider: ServiceProviderKind::Portfolio,
                account_ref: "acct-member-01".to_owned(),
                account_label: "Member Account".to_owned(),
                granted_scopes: vec!["portfolio:read".to_owned()],
                vault_ref: "vlt_member_denied_01".to_owned(),
                vault_status: VaultStatus::Available,
                processing_policy: None,
                expires_at: None,
                now: "2026-01-10T09:10:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_480_000_000,
            },
        )
        .await
        .expect_err("member role must not connect service bindings");
    assert!(matches!(
        member_err,
        ServiceBindingError::Unauthorized(ref d) if d.reason == PolicyDenialReason::InsufficientRole
    ));

    // F5: ServiceProcessingPolicy::validate() enforces OpenAPI null destination_id/provider_id
    //     on local destinations and uniqueItems on endpoint/destination arrays.
    let bad_local_fields = ServiceProcessingPolicy {
        default_destination: ProcessingDestinationWire {
            kind: "local".to_owned(),
            endpoint_id: Some("local_anvil".to_owned()),
            destination_id: Some("ext_leak".to_owned()),
            provider_id: None,
        },
        ..ServiceProcessingPolicy::default()
    };
    assert!(bad_local_fields.validate().is_err());

    let duplicate_endpoints = ServiceProcessingPolicy {
        allowed_local_endpoints: vec!["local_anvil".to_owned(), "local_anvil".to_owned()],
        ..ServiceProcessingPolicy::default()
    };
    assert!(duplicate_endpoints.validate().is_err());

    // F2: Fractional-second UTC expiry ("2026-01-10T09:10:00.999Z") is strictly AFTER "2026-01-10T09:10:00Z".
    let binding = store
        .connect(
            &owner,
            ConnectServiceBindingRequest {
                binding_id: "bnd_frac_01".to_owned(),
                provider: ServiceProviderKind::Portfolio,
                account_ref: "acct-frac-01".to_owned(),
                account_label: "Fractional Expiry Portfolio".to_owned(),
                granted_scopes: vec!["portfolio:read".to_owned()],
                vault_ref: "vlt_frac_01".to_owned(),
                vault_status: VaultStatus::Available,
                processing_policy: None,
                expires_at: Some("2026-01-10T09:10:00.999Z".to_owned()),
                now: "2026-01-10T09:10:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_480_000_000,
            },
        )
        .await
        .expect("future fractional-second expires_at must be accepted");
    assert_eq!(binding.status, ServiceConnectionStatus::Connected);

    // At 09:10:00.500Z it is still connected; at 09:10:01Z it is expired.
    let still_live = store
        .get(
            &owner,
            "bnd_frac_01",
            "2026-01-10T09:10:00.500Z",
            1_768_480_000_500,
        )
        .await
        .expect("get before fractional expiry");
    assert_eq!(still_live.status, ServiceConnectionStatus::Connected);
    let now_expired = store
        .get(
            &owner,
            "bnd_frac_01",
            "2026-01-10T09:10:01Z",
            1_768_480_001_000,
        )
        .await
        .expect("get after fractional expiry");
    assert_eq!(now_expired.status, ServiceConnectionStatus::Expired);

    // F8: Supplying both `bot_grants` and `permitted_bot_ids` fails validation explicitly.
    let mut both_grants = BTreeMap::new();
    both_grants.insert(
        BotId::parse("bot_risk_desk").unwrap(),
        vec!["portfolio:read".to_owned()],
    );
    let ambiguous_err = store
        .update(
            &owner,
            "bnd_frac_01",
            UpdateServiceBindingRequest {
                expected_revision: Revision::new(1).unwrap(),
                account_label: None,
                granted_scopes: None,
                bot_grants: Some(both_grants),
                permitted_bot_ids: Some(vec![BotId::parse("bot_risk_desk").unwrap()]),
                permitted_room_ids: None,
                processing_policy: None,
                expires_at: None,
                vault_status: None,
                renew_binding: false,
                now: "2026-01-10T09:10:00.500Z".to_owned(),
                timestamp_epoch_ms: 1_768_480_000_500,
            },
        )
        .await
        .expect_err("ambiguous bot_grants + permitted_bot_ids must fail validation");
    assert!(matches!(ambiguous_err, ServiceBindingError::Validation(_)));

    // F7: Updating expires_at / processing_policy bumps policy_version and invalidates pending disclosures.
    let digest = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
    sqlx::query(
        "INSERT INTO disclosure_proposals (
             disclosure_id, owner_principal_id, requester_bot_id, requester_display_name,
             initiating_principal_id, source_binding_id, source_run_id, destination_room_id,
             audience_scope, proposed_summary, content_sha256, non_recallable_notice,
             processing_destination_json, policy_version, status, revision, expires_at,
             created_at, updated_at
         ) VALUES (
             'dsc_policy_inv_01', 'prn_owner_human', 'bot_risk_desk', 'VIGIL',
             'prn_owner_human', 'bnd_frac_01', 'run_r1_01', 'room_night_wire',
             'room_members', 'Pending disclosure', ?, 'Cannot recall.',
             '{\"kind\":\"local\",\"endpoint_id\":\"local_anvil\"}', 1, 'pending', 1,
             '2026-01-11T09:00:00Z', '2026-01-10T09:10:00Z', '2026-01-10T09:10:00Z'
         )",
    )
    .bind(digest)
    .execute(&pool)
    .await
    .expect("seed pending disclosure");

    let renewed = store
        .update(
            &owner,
            "bnd_frac_01",
            UpdateServiceBindingRequest {
                expected_revision: Revision::new(1).unwrap(),
                account_label: None,
                granted_scopes: None,
                bot_grants: None,
                permitted_bot_ids: None,
                permitted_room_ids: None,
                processing_policy: None,
                expires_at: Some(Some("2026-06-01T00:00:00Z".to_owned())),
                vault_status: None,
                renew_binding: true,
                now: "2026-01-10T09:11:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_480_060_000,
            },
        )
        .await
        .expect("renew binding expiry");
    assert_eq!(renewed.policy_version, 2);
    let dsc_status: String = sqlx::query_scalar(
        "SELECT status FROM disclosure_proposals WHERE disclosure_id = 'dsc_policy_inv_01'",
    )
    .fetch_one(&pool)
    .await
    .expect("read disclosure status");
    assert_eq!(dsc_status, "invalidated");

    // Grant vigil bot & room_night_wire, then verify F10 (disabled bot & archived room fail closed).
    let granted = store
        .update(
            &owner,
            "bnd_frac_01",
            UpdateServiceBindingRequest {
                expected_revision: Revision::new(2).unwrap(),
                account_label: None,
                granted_scopes: None,
                bot_grants: None,
                permitted_bot_ids: Some(vec![BotId::parse("bot_risk_desk").unwrap()]),
                permitted_room_ids: Some(vec![RoomId::parse("room_night_wire").unwrap()]),
                processing_policy: None,
                expires_at: None,
                vault_status: None,
                renew_binding: false,
                now: "2026-01-10T09:12:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_480_120_000,
            },
        )
        .await
        .expect("grant vigil and room");
    let granted_policy_rev = Revision::new(granted.policy_version).unwrap();

    // Disable bot in `bots` catalog -> invocation must fail closed even with grant row.
    sqlx::query(
        "UPDATE bots
         SET status = 'disabled', disabled_at = '2026-01-10T09:12:30Z',
             revision = 2, updated_at = '2026-01-10T09:12:30Z'
         WHERE bot_id = 'bot_risk_desk'",
    )
    .execute(&pool)
    .await
    .expect("disable bot");
    let disabled_bot_err = store
        .authorize_invocation(ServiceInvocationRequest {
            caller: vigil_bot.clone(),
            binding_id: "bnd_frac_01".to_owned(),
            room_id: Some(RoomId::parse("room_night_wire").unwrap()),
            initiating_user_scopes: scopes_set(&["portfolio:read"]),
            room_policy_scopes: scopes_set(&["portfolio:read"]),
            bot_grant_scopes: scopes_set(&["portfolio:read"]),
            approval_scopes: scopes_set(&["portfolio:read"]),
            requested_scopes: scopes_set(&["portfolio:read"]),
            approval_granted_by_human: true,
            approval_expired: false,
            expected_policy_version: granted_policy_rev,
            policy_revision_matches: true,
            now: "2026-01-10T09:13:00Z".to_owned(),
            timestamp_epoch_ms: 1_768_480_180_000,
        })
        .await
        .expect_err("disabled bot must fail closed");
    assert!(matches!(
        disabled_bot_err,
        ServiceBindingError::Unauthorized(ref d) if d.reason == PolicyDenialReason::BotGrantRequired
    ));

    // Re-enable bot, archive room -> room_settings.room_status = 'archived' must fail closed!
    sqlx::query(
        "UPDATE bots
         SET status = 'active', disabled_at = NULL,
             revision = 3, updated_at = '2026-01-10T09:13:30Z'
         WHERE bot_id = 'bot_risk_desk'",
    )
    .execute(&pool)
    .await
    .expect("re-enable bot");
    sqlx::query(
        "UPDATE room_settings
         SET room_status = 'archived', archived_at = '2026-01-10T09:13:30Z',
             updated_at = '2026-01-10T09:13:30Z'
         WHERE room_id = 'room_night_wire'",
    )
    .execute(&pool)
    .await
    .expect("archive room");
    let archived_room_err = store
        .authorize_invocation(ServiceInvocationRequest {
            caller: vigil_bot.clone(),
            binding_id: "bnd_frac_01".to_owned(),
            room_id: Some(RoomId::parse("room_night_wire").unwrap()),
            initiating_user_scopes: scopes_set(&["portfolio:read"]),
            room_policy_scopes: scopes_set(&["portfolio:read"]),
            bot_grant_scopes: scopes_set(&["portfolio:read"]),
            approval_scopes: scopes_set(&["portfolio:read"]),
            requested_scopes: scopes_set(&["portfolio:read"]),
            approval_granted_by_human: true,
            approval_expired: false,
            expected_policy_version: granted_policy_rev,
            policy_revision_matches: true,
            now: "2026-01-10T09:14:00Z".to_owned(),
            timestamp_epoch_ms: 1_768_480_240_000,
        })
        .await
        .expect_err("archived room must fail closed");
    assert!(matches!(
        archived_room_err,
        ServiceBindingError::Unauthorized(ref d)
            if d.reason == PolicyDenialReason::RoomMembershipDenied
    ));

    // Revoke binding -> verify F1 (cross-principal invocation of revoked binding returns
    // CrossPrincipalAccessDenied, NOT BindingRevoked) and F9 (revoked cross-room bot logs
    // matching denial reason).
    let revoked = store
        .revoke(
            &owner,
            "bnd_frac_01",
            RevokeServiceBindingRequest {
                expected_revision: Revision::new(3).unwrap(),
                reason: Some("done".to_owned()),
                now: "2026-01-10T09:15:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_480_300_000,
            },
        )
        .await
        .expect("revoke binding");

    // F1: Cross-principal invocation on revoked binding must NOT leak revocation state!
    let cross_revoked = store
        .authorize_invocation(ServiceInvocationRequest {
            caller: other_human.clone(),
            binding_id: "bnd_frac_01".to_owned(),
            room_id: None,
            initiating_user_scopes: scopes_set(&["portfolio:read"]),
            room_policy_scopes: scopes_set(&["portfolio:read"]),
            bot_grant_scopes: scopes_set(&["portfolio:read"]),
            approval_scopes: scopes_set(&["portfolio:read"]),
            requested_scopes: scopes_set(&["portfolio:read"]),
            approval_granted_by_human: true,
            approval_expired: false,
            expected_policy_version: revoked.policy_version,
            policy_revision_matches: true,
            now: "2026-01-10T09:16:00Z".to_owned(),
            timestamp_epoch_ms: 1_768_480_360_000,
        })
        .await
        .expect_err("cross-principal call on revoked binding must deny");
    assert!(matches!(
        cross_revoked,
        ServiceBindingError::Unauthorized(ref d)
            if d.reason == PolicyDenialReason::CrossPrincipalAccessDenied
    ));

    // R2-F1: Cross-principal update() and revoke() on a revoked binding must return
    // CrossPrincipalAccessDenied (not ResourceRevokedOrDeleted), while owner calls
    // receive ResourceRevokedOrDeleted.
    let cross_update_revoked = store
        .update(
            &other_human,
            "bnd_frac_01",
            UpdateServiceBindingRequest {
                expected_revision: Revision::new(4).unwrap(),
                account_label: Some("Foreign Update".to_owned()),
                granted_scopes: None,
                bot_grants: None,
                permitted_bot_ids: None,
                permitted_room_ids: None,
                processing_policy: None,
                expires_at: None,
                vault_status: None,
                renew_binding: false,
                now: "2026-01-10T09:16:10Z".to_owned(),
                timestamp_epoch_ms: 1_768_480_370_000,
            },
        )
        .await
        .expect_err("cross-principal update on revoked binding must deny");
    assert!(matches!(
        cross_update_revoked,
        ServiceBindingError::Unauthorized(ref d)
            if d.reason == PolicyDenialReason::CrossPrincipalAccessDenied
    ));

    let cross_revoke_revoked = store
        .revoke(
            &other_human,
            "bnd_frac_01",
            RevokeServiceBindingRequest {
                expected_revision: Revision::new(4).unwrap(),
                reason: Some("foreign probe".to_owned()),
                now: "2026-01-10T09:16:20Z".to_owned(),
                timestamp_epoch_ms: 1_768_480_380_000,
            },
        )
        .await
        .expect_err("cross-principal revoke on revoked binding must deny");
    assert!(matches!(
        cross_revoke_revoked,
        ServiceBindingError::Unauthorized(ref d)
            if d.reason == PolicyDenialReason::CrossPrincipalAccessDenied
    ));

    let owner_update_revoked = store
        .update(
            &owner,
            "bnd_frac_01",
            UpdateServiceBindingRequest {
                expected_revision: Revision::new(4).unwrap(),
                account_label: Some("Owner Update".to_owned()),
                granted_scopes: None,
                bot_grants: None,
                permitted_bot_ids: None,
                permitted_room_ids: None,
                processing_policy: None,
                expires_at: None,
                vault_status: None,
                renew_binding: false,
                now: "2026-01-10T09:16:30Z".to_owned(),
                timestamp_epoch_ms: 1_768_480_390_000,
            },
        )
        .await
        .expect_err("owner update on revoked binding must deny as ResourceRevokedOrDeleted");
    assert!(matches!(
        owner_update_revoked,
        ServiceBindingError::Unauthorized(ref d)
            if d.reason == PolicyDenialReason::ResourceRevokedOrDeleted
    ));

    let owner_revoke_revoked = store
        .revoke(
            &owner,
            "bnd_frac_01",
            RevokeServiceBindingRequest {
                expected_revision: Revision::new(4).unwrap(),
                reason: Some("second revoke".to_owned()),
                now: "2026-01-10T09:16:40Z".to_owned(),
                timestamp_epoch_ms: 1_768_480_400_000,
            },
        )
        .await
        .expect_err("owner second revoke on revoked binding must deny as ResourceRevokedOrDeleted");
    assert!(matches!(
        owner_revoke_revoked,
        ServiceBindingError::Unauthorized(ref d)
            if d.reason == PolicyDenialReason::ResourceRevokedOrDeleted
    ));

    // F9: Revoked cross-room bot call logs summary matching BotCrossRoomAccessDenied.
    let revoked_cross_room = store
        .authorize_invocation(ServiceInvocationRequest {
            caller: vigil_bot,
            binding_id: "bnd_frac_01".to_owned(),
            room_id: Some(RoomId::parse("room_other").unwrap()),
            initiating_user_scopes: scopes_set(&["portfolio:read"]),
            room_policy_scopes: scopes_set(&["portfolio:read"]),
            bot_grant_scopes: scopes_set(&["portfolio:read"]),
            approval_scopes: scopes_set(&["portfolio:read"]),
            requested_scopes: scopes_set(&["portfolio:read"]),
            approval_granted_by_human: true,
            approval_expired: false,
            expected_policy_version: revoked.policy_version,
            policy_revision_matches: true,
            now: "2026-01-10T09:17:00Z".to_owned(),
            timestamp_epoch_ms: 1_768_480_420_000,
        })
        .await
        .expect_err("revoked cross-room bot must deny");
    assert!(matches!(
        revoked_cross_room,
        ServiceBindingError::Unauthorized(ref d)
            if d.reason == PolicyDenialReason::BotCrossRoomAccessDenied
    ));
    let latest_summary: String = sqlx::query_scalar(
        "SELECT summary FROM service_binding_activity
         WHERE binding_id = 'bnd_frac_01'
         ORDER BY occurred_at DESC, activity_id DESC
         LIMIT 1",
    )
    .fetch_one(&pool)
    .await
    .expect("read latest activity summary");
    assert!(
        latest_summary.contains("bot_cross_room_access_denied"),
        "expected activity summary to match denial reason, got: {latest_summary}"
    );

    // F3: service_binding_activity is strictly append-only (DELETE fails closed).
    assert!(
        sqlx::query("DELETE FROM service_binding_activity WHERE binding_id = 'bnd_frac_01'")
            .execute(&pool)
            .await
            .is_err(),
        "DELETE on service_binding_activity must fail closed"
    );

    // F11: Revoked binding rows freeze non-status columns and reject additional sensitive markers.
    assert!(
        sqlx::query(
            "UPDATE service_bindings
             SET account_label = 'Tampered after revoke', revision = 5
             WHERE binding_id = 'bnd_frac_01'"
        )
        .execute(&pool)
        .await
        .is_err(),
        "revoked service binding must freeze account_label and scopes"
    );
    assert!(
        sqlx::query(
            "INSERT INTO service_bindings (
                 binding_id, owner_principal_id, provider, account_ref, account_label,
                 granted_scopes_json, read_only, status, vault_ref, vault_status,
                 processing_policy_json, policy_version, revision, created_at, updated_at
             ) VALUES (
                 'bnd_sess_bad', 'prn_owner_human', 'portfolio', 'acct-safe-01',
                 'Contains tq_session cookie', '[\"portfolio:read\"]', 1, 'connected',
                 'vlt_safe_sess_01', 'available', '{}', 1, 1,
                 '2026-01-10T09:00:00Z', '2026-01-10T09:00:00Z'
             )"
        )
        .execute(&pool)
        .await
        .is_err(),
        "trigger must reject tq_session in account_label"
    );

    // F4: INSERT OR REPLACE is blocked on memories (by memory_rowid) and on all 5 monotonic/grant tables.
    assert!(
        sqlx::query(
            "INSERT OR REPLACE INTO privacy_policy_epochs
             (owner_principal_id, policy_version, revocation_epoch, updated_at)
             VALUES ('prn_owner_human', 1, 1, '2026-01-10T09:20:00Z')"
        )
        .execute(&pool)
        .await
        .is_err(),
        "INSERT OR REPLACE must not reset privacy_policy_epochs"
    );
    assert!(
        sqlx::query(
            "INSERT OR REPLACE INTO room_privacy_policies (
                 room_id, policy_version, memory_capture_mode, memory_recall_enabled,
                 allow_service_invocations, allowed_service_providers_json,
                 default_disclosure_requires_approval, local_only_processing,
                 paid_ai_disabled_in_v1, updated_by_principal_id, updated_at
             ) VALUES (
                 'room_night_wire', 1, 'explicit_only', 1, 0, '[]', 1, 1, 1,
                 'prn_owner_human', '2026-01-10T09:20:00Z'
             )"
        )
        .execute(&pool)
        .await
        .is_err(),
        "INSERT OR REPLACE must not reset room_privacy_policies"
    );
    sqlx::query(
        "INSERT INTO memories (
             memory_rowid, memory_id, owner_principal_id, subject, content, scope, visibility,
             author_principal_id, capture_method, confidence, confirmation_status,
             status, excluded_from_recall, version, revision, policy_version,
             created_at, updated_at, updated_by_principal_id
         ) VALUES (
             77, 'mem_orig_77', 'prn_owner_human', 'Alpha', 'Original searchable token alpha',
             'user_private', 'owner_private', 'prn_owner_human', 'explicit_user_save',
             1.0, 'confirmed', 'active', 0, 1, 1, 1,
             '2026-01-10T09:00:00Z', '2026-01-10T09:00:00Z', 'prn_owner_human'
         )",
    )
    .execute(&pool)
    .await
    .expect("seed memory rowid 77");
    assert!(
        sqlx::query(
            "INSERT OR REPLACE INTO memories (
                 memory_rowid, memory_id, owner_principal_id, subject, content, scope, visibility,
                 author_principal_id, capture_method, confidence, confirmation_status,
                 status, excluded_from_recall, version, revision, policy_version,
                 created_at, updated_at, updated_by_principal_id
             ) VALUES (
                 77, 'mem_replaced_77', 'prn_owner_human', 'Beta', 'Replaced content',
                 'user_private', 'owner_private', 'prn_owner_human', 'explicit_user_save',
                 1.0, 'confirmed', 'active', 0, 1, 1, 1,
                 '2026-01-10T09:01:00Z', '2026-01-10T09:01:00Z', 'prn_owner_human'
             )"
        )
        .execute(&pool)
        .await
        .is_err(),
        "INSERT OR REPLACE colliding on memory_rowid must fail closed to protect FTS5 sync"
    );

    sqlx::query(
        "INSERT INTO deletion_jobs (
             deletion_id, owner_principal_id, target_kind, target_id_digest,
             status, immediately_unavailable, conversation_history_unaffected,
             purge_target_seconds, backup_retention_days, backup_retention_notice,
             revision, requested_at, updated_at, completed_at
         ) VALUES (
             'del_001', 'prn_owner_human', 'saved_memory', ?,
             'in_progress', 1, 1, 3600, 14, 'Backups expire in 14d.',
             1, '2026-01-10T09:00:00Z', '2026-01-10T09:00:00Z', NULL
         )",
    )
    .bind(digest)
    .execute(&pool)
    .await
    .expect("seed deletion job");
    sqlx::query(
        "INSERT INTO deletion_surface_progress (deletion_id, surface, status, updated_at)
         VALUES ('del_001', 'fts5_index', 'purged', '2026-01-10T09:00:00Z')",
    )
    .execute(&pool)
    .await
    .expect("seed purged surface progress");
    assert!(
        sqlx::query(
            "INSERT OR REPLACE INTO deletion_surface_progress (deletion_id, surface, status, updated_at)
             VALUES ('del_001', 'fts5_index', 'pending', '2026-01-10T09:01:00Z')"
        )
        .execute(&pool)
        .await
        .is_err(),
        "INSERT OR REPLACE must not regress purged deletion_surface_progress"
    );

    pool.close().await;
}
