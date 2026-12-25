//! Schema, migration, invariant and tamper-detection tests for v4 multi-bot rooms
//! (`terminalq-02-rooms:T202`, R001, R002, R006, R021).

#![forbid(unsafe_code)]

use sha2::{Digest, Sha256};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use terminalq_store::STORE_SCHEMA_VERSION;
use terminalq_store::migrations::{self, MigrationError};
use terminalq_store::startup;

const INITIAL_MIGRATION_SQL: &str = include_str!("../migrations/0001_initial.sql");
const PREFERENCES_MIGRATION_SQL: &str = include_str!("../migrations/0002_preferences.sql");
const VERSIONED_MIGRATION_SQL: &str = include_str!("../schema/0002_versioned_migrations.sql");
const DISPATCH_MIGRATION_SQL: &str = include_str!("../migrations/0003_event_dispatch_cursors.sql");
const ROOMS_MIGRATION_SQL: &str = include_str!("../migrations/0004_rooms_multi_bot.sql");

static NEXT_DIR: AtomicU64 = AtomicU64::new(1);

struct TestDir(PathBuf);

impl TestDir {
    fn new(label: &str) -> Self {
        let seq = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "terminalq-rooms-schema-{label}-{}-{seq}",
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

async fn seed_v3_store_via_migrations(path: &Path) -> Vec<(i64, String, Vec<u8>)> {
    let pool = connect(path, true).await;
    sqlx::raw_sql(INITIAL_MIGRATION_SQL)
        .execute(&pool)
        .await
        .expect("apply 0001");
    sqlx::raw_sql(PREFERENCES_MIGRATION_SQL)
        .execute(&pool)
        .await
        .expect("apply 0002 preferences");
    sqlx::raw_sql(VERSIONED_MIGRATION_SQL)
        .execute(&pool)
        .await
        .expect("apply 0002 versioned");
    sqlx::raw_sql(DISPATCH_MIGRATION_SQL)
        .execute(&pool)
        .await
        .expect("apply 0003 dispatch");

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
        .expect("seed v1-v3 ledger");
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
             ('room_night_wire', 2, 3);
         INSERT INTO resource_states (resource_id, room_id, revision, state_json, updated_at) VALUES
             ('res_brief_1', 'room_night_wire', 2, '{\"status\":\"filed\"}', '2026-01-10T09:02:00Z');
         INSERT INTO durable_events (
             event_id, room_id, room_sequence, event_type, entity_id, entity_revision,
             cause_kind, actor_principal_id, occurred_at, payload_json
         ) VALUES (
             'evt_seed.0001', 'room_night_wire', 1, 'submission.filing', 'res_brief_1', 1,
             'submission', 'prn_owner', '2026-01-10T09:01:00Z', '{\"status\":\"active\"}'
         );
         INSERT INTO user_preferences (principal_id, last_selected_room_id, revision, updated_at) VALUES
             ('prn_owner', 'room_night_wire', 2, '2026-01-10T09:03:00Z');
         INSERT INTO event_dispatch_cursors (room_id, last_dispatched_sequence) VALUES
             ('room_night_wire', 1);",
    )
    .execute(&pool)
    .await
    .expect("seed v3 foundation rows");

    sqlx::query("PRAGMA user_version = 3")
        .execute(&pool)
        .await
        .expect("set user_version = 3");

    assert_eq!(
        migrations::inspect(&pool)
            .await
            .expect("v3 store must inspect cleanly")
            .version,
        3
    );
    pool.close().await;
    ledgers
}

async fn seed_v4_principals_and_rooms(pool: &sqlx::SqlitePool) {
    sqlx::raw_sql(
        "INSERT INTO principals (id, kind, display_name, created_at) VALUES
             ('prn_owner', 'human', 'Owner Human', '2026-01-10T09:00:00Z'),
             ('prn_member', 'human', 'Member Human', '2026-01-10T09:00:00Z'),
             ('prn_viewer', 'human', 'Viewer Human', '2026-01-10T09:00:00Z'),
             ('bot_quill', 'bot', 'QUILL', '2026-01-10T09:00:00Z'),
             ('bot_vigil', 'bot', 'VIGIL', '2026-01-10T09:00:00Z');
         INSERT INTO rooms (id, owner_principal_id, title, created_at) VALUES
             ('room_alpha', 'prn_owner', 'Alpha Room', '2026-01-10T09:00:00Z'),
             ('room_beta', 'prn_owner', 'Beta Room', '2026-01-10T09:00:00Z');
         INSERT INTO room_members (room_id, principal_id, role) VALUES
             ('room_alpha', 'prn_member', 'member'),
             ('room_alpha', 'bot_quill', 'member'),
             ('room_alpha', 'bot_vigil', 'member'),
             ('room_beta', 'bot_quill', 'member');",
    )
    .execute(pool)
    .await
    .expect("seed v4 principals and rooms");
}

#[tokio::test]
async fn fresh_store_and_v3_upgrade_install_v4_schema_preserving_foundation_rows_and_checksums() {
    const {
        assert!(STORE_SCHEMA_VERSION >= 4);
    }

    let dir = TestDir::new("upgrade");

    // 1. Fresh store via migrations::migrate advances 0 -> STORE_SCHEMA_VERSION cleanly.
    let fresh_path = dir.path().join("fresh.sqlite3");
    let fresh_pool = connect(&fresh_path, true).await;
    let fresh_report = migrations::migrate(&fresh_pool)
        .await
        .expect("migrate fresh store to latest schema");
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

    // 2. Fresh store via startup::open_local initializes current schema + both ledgers + default Night Wire settings.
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
    let nw_settings: (String, String, String, i64, i64) = sqlx::query_as(
        "SELECT profile, room_kind, room_status, durable_memory_enabled, backup_excluded
         FROM room_settings WHERE room_id = 'room_night_wire'",
    )
    .fetch_one(&startup_pool)
    .await
    .expect("auto-created night wire room settings");
    assert_eq!(
        nw_settings,
        (
            "night_wire".to_owned(),
            "persistent".to_owned(),
            "active".to_owned(),
            1,
            0
        )
    );
    startup_pool.close().await;

    // 3. Supported v3 -> v4 upgrade via migrations::migrate preserves all rows & v1-v3 checksums.
    let v3_path = dir.path().join("upgrade-v3.sqlite3");
    let expected_v1_to_v3 = seed_v3_store_via_migrations(&v3_path).await;

    let v3_pool = connect(&v3_path, false).await;
    let upgrade = migrations::migrate(&v3_pool)
        .await
        .expect("upgrade v3 store through v4 to current schema");
    assert_eq!(upgrade.from_version, 3);
    assert_eq!(upgrade.to_version, STORE_SCHEMA_VERSION);
    assert_eq!(
        upgrade.applied_versions,
        (4..=STORE_SCHEMA_VERSION).collect::<Vec<_>>()
    );
    assert_eq!(
        migrations::inspect(&v3_pool)
            .await
            .expect("inspect upgraded store")
            .version,
        STORE_SCHEMA_VERSION
    );

    // Checksums for 0001-0003 stay identical and 0004 checksum is recorded.
    let ledger_rows: Vec<(i64, String, Vec<u8>)> = sqlx::query_as(
        "SELECT version, name, checksum FROM terminalq_schema_migrations ORDER BY version",
    )
    .fetch_all(&v3_pool)
    .await
    .expect("read migration ledger after v3->v4 upgrade");
    assert_eq!(ledger_rows.len(), STORE_SCHEMA_VERSION as usize);
    assert_eq!(&ledger_rows[..3], expected_v1_to_v3.as_slice());
    assert_eq!(ledger_rows[3].0, 4);
    assert_eq!(ledger_rows[3].1, "rooms_multi_bot");
    assert_eq!(
        ledger_rows[3].2,
        Sha256::digest(ROOMS_MIGRATION_SQL.as_bytes()).to_vec()
    );

    // All existing foundation rows survive untouched.
    let preserved_event: String =
        sqlx::query_scalar("SELECT event_id FROM durable_events WHERE room_id = 'room_night_wire'")
            .fetch_one(&v3_pool)
            .await
            .expect("preserved durable event");
    assert_eq!(preserved_event, "evt_seed.0001");
    let preserved_pref: (Option<String>, i64) = sqlx::query_as(
        "SELECT last_selected_room_id, revision FROM user_preferences WHERE principal_id = 'prn_owner'",
    )
    .fetch_one(&v3_pool)
    .await
    .expect("preserved preference");
    assert_eq!(preserved_pref, (Some("room_night_wire".to_owned()), 2));
    let preserved_cursor: i64 = sqlx::query_scalar(
        "SELECT last_dispatched_sequence FROM event_dispatch_cursors WHERE room_id = 'room_night_wire'",
    )
    .fetch_one(&v3_pool)
    .await
    .expect("preserved dispatch cursor");
    assert_eq!(preserved_cursor, 1);

    // Existing v3 rooms and members were backfilled cleanly into v4 tables.
    let backfilled_settings: Vec<(String, String, String, i64, i64)> = sqlx::query_as(
        "SELECT room_id, profile, room_kind, durable_memory_enabled, backup_excluded
         FROM room_settings ORDER BY room_id",
    )
    .fetch_all(&v3_pool)
    .await
    .expect("backfilled room_settings");
    assert_eq!(
        backfilled_settings,
        vec![
            (
                "room_general".to_owned(),
                "general".to_owned(),
                "persistent".to_owned(),
                1,
                0
            ),
            (
                "room_night_wire".to_owned(),
                "night_wire".to_owned(),
                "persistent".to_owned(),
                1,
                0
            ),
        ]
    );
    let backfilled_members: Vec<(String, String, String, String, i64)> = sqlx::query_as(
        "SELECT room_id, principal_id, room_role, status, history_visible_from_seq
         FROM room_member_details
         WHERE room_id = 'room_night_wire'
         ORDER BY principal_id",
    )
    .fetch_all(&v3_pool)
    .await
    .expect("backfilled room_member_details");
    assert_eq!(
        backfilled_members,
        vec![
            (
                "room_night_wire".to_owned(),
                "bot_quill".to_owned(),
                "member".to_owned(),
                "active".to_owned(),
                0
            ),
            (
                "room_night_wire".to_owned(),
                "prn_collab".to_owned(),
                "member".to_owned(),
                "active".to_owned(),
                0
            ),
            (
                "room_night_wire".to_owned(),
                "prn_owner".to_owned(),
                "owner".to_owned(),
                "active".to_owned(),
                0
            ),
        ]
    );

    // Ensure startup::ensure_managed_store_ready accepts the migrated v4 store.
    startup::ensure_managed_store_ready(&v3_pool, false)
        .await
        .expect("startup validation accepts v4 store");
    v3_pool.close().await;

    // 4. Managed v3 store (with _sqlx_migrations 1..=3) upgrades cleanly through startup::open_local.
    let ref_path = dir.path().join("sqlx-ref.sqlite3");
    let ref_pool = startup::open_local(&ref_path, false)
        .await
        .expect("create reference store for v1-v3 sqlx checksums");
    let sqlx_v1_v3: Vec<(i64, String, Vec<u8>)> = sqlx::query_as(
        "SELECT version, description, checksum FROM _sqlx_migrations WHERE version <= 3 ORDER BY version",
    )
    .fetch_all(&ref_pool)
    .await
    .expect("read v1-v3 sqlx checksums");
    ref_pool.close().await;

    let managed_v3_path = dir.path().join("managed-v3.sqlite3");
    let _ = seed_v3_store_via_migrations(&managed_v3_path).await;
    let managed_v3_pool = connect(&managed_v3_path, false).await;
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
    .execute(&managed_v3_pool)
    .await
    .expect("create _sqlx_migrations on v3 store");
    for (version, description, checksum) in sqlx_v1_v3 {
        sqlx::query(
            "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time)
             VALUES (?, ?, TRUE, ?, 0)",
        )
        .bind(version)
        .bind(description)
        .bind(checksum)
        .execute(&managed_v3_pool)
        .await
        .expect("insert v1-v3 sqlx ledger row");
    }
    managed_v3_pool.close().await;

    let opened_v4 = startup::open_local(&managed_v3_path, false)
        .await
        .expect("startup::open_local upgrades managed v3 store");
    let user_version: i64 = sqlx::query_scalar("PRAGMA user_version")
        .fetch_one(&opened_v4)
        .await
        .expect("read user_version");
    assert_eq!(user_version, i64::from(STORE_SCHEMA_VERSION));
    let preserved_title: String =
        sqlx::query_scalar("SELECT title FROM rooms WHERE id = 'room_general'")
            .fetch_one(&opened_v4)
            .await
            .expect("read preserved room");
    assert_eq!(preserved_title, "General Desk");
    opened_v4.close().await;
}

#[tokio::test]
async fn database_invariants_reject_bot_owners_invalid_roles_bad_limits_and_enforce_temp_and_tombstone_rules()
 {
    let dir = TestDir::new("invariants");
    let path = dir.path().join("invariants.sqlite3");
    let pool = startup::open_local(&path, false)
        .await
        .expect("open fresh v4 store");
    seed_v4_principals_and_rooms(&pool).await;

    // 1. Bot owners are rejected everywhere (rooms, room_member_details, invitations).
    assert!(
        sqlx::query(
            "INSERT INTO rooms (id, owner_principal_id, title, created_at)
             VALUES ('room_bot_owned', 'bot_quill', 'Invalid Bot Room', '2026-01-10T09:00:00Z')",
        )
        .execute(&pool)
        .await
        .is_err(),
        "bot principal must not own a room"
    );
    assert!(
        sqlx::query(
            "UPDATE room_member_details SET room_role = 'owner'
             WHERE room_id = 'room_alpha' AND principal_id = 'bot_quill'",
        )
        .execute(&pool)
        .await
        .is_err(),
        "bot member must not hold owner room_role"
    );
    assert!(
        sqlx::query(
            "UPDATE room_member_details SET room_role = 'owner'
             WHERE room_id = 'room_alpha' AND principal_id = 'prn_member'",
        )
        .execute(&pool)
        .await
        .is_err(),
        "non-owner human must not hold owner room_role"
    );
    assert!(
        sqlx::query(
            "UPDATE room_member_details SET room_role = 'member'
             WHERE room_id = 'room_alpha' AND principal_id = 'prn_owner'",
        )
        .execute(&pool)
        .await
        .is_err(),
        "room owner must not be demoted in room_member_details"
    );
    assert!(
        sqlx::query(
            "DELETE FROM room_member_details
             WHERE room_id = 'room_alpha' AND principal_id = 'prn_owner'",
        )
        .execute(&pool)
        .await
        .is_err(),
        "room owner detail row must not be deleted"
    );

    // 2. Invalid room roles & human/bot metadata separation fail closed.
    assert!(
        sqlx::query(
            "INSERT INTO room_member_details (
                 room_id, principal_id, room_role, status, history_visible_from_seq, joined_at
             ) VALUES (
                 'room_alpha', 'prn_viewer', 'admin', 'active', 5, '2026-01-10T09:10:00Z'
             )",
        )
        .execute(&pool)
        .await
        .is_err(),
        "invalid room_role 'admin' must fail closed"
    );
    assert!(
        sqlx::query(
            "INSERT INTO room_member_details (
                 room_id, principal_id, room_role, status, history_visible_from_seq,
                 availability_status, joined_at
             ) VALUES (
                 'room_alpha', 'prn_viewer', 'viewer', 'active', 5,
                 'available', '2026-01-10T09:10:00Z'
             )",
        )
        .execute(&pool)
        .await
        .is_err(),
        "human member must not carry bot availability metadata"
    );
    assert!(
        sqlx::query(
            "UPDATE room_member_details SET personal_resource_access_granted = 1
             WHERE room_id = 'room_alpha' AND principal_id = 'bot_quill'",
        )
        .execute(&pool)
        .await
        .is_err(),
        "joining must never grant personal_resource_access_granted"
    );
    assert!(
        sqlx::query(
            "INSERT INTO room_invitations (
                 invitation_id, room_id, invitation_code, invitee_principal_id,
                 invited_by_principal_id, room_role, status, revision, history_mode,
                 history_visible_from_seq, history_boundary_summary, included_context_summary,
                 owner_confirmed_disclosure, created_at, expires_at
             ) VALUES (
                 'inv_bad_role', 'room_alpha', 'CodeBadRole1', 'prn_viewer',
                 'prn_owner', 'owner', 'pending', 1, 'future_only',
                 10, 'Future messages only', 'Future messages only',
                 0, '2026-01-10T09:10:00Z', '2026-01-11T09:10:00Z'
             )",
        )
        .execute(&pool)
        .await
        .is_err(),
        "invitation must not grant owner role"
    );
    assert!(
        sqlx::query(
            "INSERT INTO room_invitations (
                 invitation_id, room_id, invitation_code, invitee_principal_id,
                 invited_by_principal_id, room_role, status, revision, history_mode,
                 history_visible_from_seq, history_boundary_summary, included_context_summary,
                 owner_confirmed_disclosure, created_at, expires_at
             ) VALUES (
                 'inv_bot_nodisc', 'room_alpha', 'CodeBotNoDisc', 'bot_vigil',
                 'prn_owner', 'member', 'pending', 1, 'future_only',
                 10, 'Future messages only', 'Future messages only',
                 0, '2026-01-10T09:10:00Z', '2026-01-11T09:10:00Z'
             )",
        )
        .execute(&pool)
        .await
        .is_err(),
        "bot invitation without confirmed disclosure must fail closed"
    );
    assert!(
        sqlx::query(
            "INSERT INTO room_invitations (
                 invitation_id, room_id, invitation_code, invitee_principal_id,
                 invited_by_principal_id, room_role, status, revision, history_mode,
                 history_visible_from_seq, history_boundary_summary, included_context_summary,
                 owner_confirmed_disclosure, created_at, expires_at
             ) VALUES (
                 'inv_non_owner', 'room_alpha', 'CodeNonOwner1', 'prn_viewer',
                 'prn_member', 'viewer', 'pending', 1, 'future_only',
                 10, 'Future messages only', 'Future messages only',
                 0, '2026-01-10T09:10:00Z', '2026-01-11T09:10:00Z'
             )",
        )
        .execute(&pool)
        .await
        .is_err(),
        "non-owner must not issue room invitations"
    );

    // 3. Out-of-range execution limits and invalid reply policies fail closed.
    for (label, update_sql) in [
        (
            "max_active_turns_per_bot=2",
            "UPDATE room_settings SET max_active_turns_per_bot = 2 WHERE room_id = 'room_alpha'",
        ),
        (
            "max_bot_replies_per_message=4",
            "UPDATE room_settings SET max_bot_replies_per_message = 4 WHERE room_id = 'room_alpha'",
        ),
        (
            "max_bot_replies_per_message=0",
            "UPDATE room_settings SET max_bot_replies_per_message = 0 WHERE room_id = 'room_alpha'",
        ),
        (
            "max_handoff_hops=3",
            "UPDATE room_settings SET max_handoff_hops = 3 WHERE room_id = 'room_alpha'",
        ),
        (
            "max_runs_per_turn=13",
            "UPDATE room_settings SET max_runs_per_turn = 13 WHERE room_id = 'room_alpha'",
        ),
        (
            "max_tool_calls_per_turn=65",
            "UPDATE room_settings SET max_tool_calls_per_turn = 65 WHERE room_id = 'room_alpha'",
        ),
        (
            "token_budget=255",
            "UPDATE room_settings SET token_budget = 255 WHERE room_id = 'room_alpha'",
        ),
        (
            "token_budget=200001",
            "UPDATE room_settings SET token_budget = 200001 WHERE room_id = 'room_alpha'",
        ),
        (
            "run_timeout_seconds=4",
            "UPDATE room_settings SET run_timeout_seconds = 4 WHERE room_id = 'room_alpha'",
        ),
        (
            "run_timeout_seconds=61",
            "UPDATE room_settings SET run_timeout_seconds = 61 WHERE room_id = 'room_alpha'",
        ),
        (
            "coordinator_opt_in_without_coordinator",
            "UPDATE room_settings SET reply_policy_mode = 'coordinator_opt_in', coordinator_principal_id = NULL WHERE room_id = 'room_alpha'",
        ),
        (
            "explicit_only_with_coordinator",
            "UPDATE room_settings SET reply_policy_mode = 'explicit_only', coordinator_principal_id = 'bot_quill' WHERE room_id = 'room_alpha'",
        ),
        (
            "human_coordinator",
            "UPDATE room_settings SET reply_policy_mode = 'coordinator_opt_in', coordinator_principal_id = 'prn_member' WHERE room_id = 'room_alpha'",
        ),
    ] {
        assert!(
            sqlx::query(update_sql).execute(&pool).await.is_err(),
            "out-of-range limit or invalid reply policy '{label}' must fail closed"
        );
    }

    // Valid lowered limits and bot coordinator opt-in succeed.
    sqlx::query(
        "UPDATE room_settings
         SET reply_policy_mode = 'coordinator_opt_in',
             coordinator_principal_id = 'bot_quill',
             max_bot_replies_per_message = 2,
             max_handoff_hops = 1,
             run_timeout_seconds = 30,
             policy_revision = 1
         WHERE room_id = 'room_alpha'",
    )
    .execute(&pool)
    .await
    .expect("valid lowered limits and bot coordinator succeed");

    // 4. Temporary rooms default to backup_excluded = 1 and durable_memory_enabled = 0, and reject overrides.
    sqlx::query(
        "INSERT INTO rooms (id, owner_principal_id, title, created_at)
         VALUES ('room_temp', 'prn_owner', 'Scratchpad', '2026-01-10T09:00:00Z')",
    )
    .execute(&pool)
    .await
    .expect("insert temporary room shell");
    sqlx::query(
        "INSERT OR REPLACE INTO room_settings (room_id, room_kind, expires_at, updated_at)
         VALUES ('room_temp', 'temporary', '2026-01-11T09:00:00Z', '2026-01-10T09:00:00Z')",
    )
    .execute(&pool)
    .await
    .expect("insert temporary room settings using column defaults");

    let temp_flags: (i64, i64, String) = sqlx::query_as(
        "SELECT backup_excluded, durable_memory_enabled, room_status
         FROM room_settings WHERE room_id = 'room_temp'",
    )
    .fetch_one(&pool)
    .await
    .expect("read temporary room default flags");
    assert_eq!(temp_flags, (1, 0, "active".to_owned()));

    assert!(
        sqlx::query("UPDATE room_settings SET backup_excluded = 0 WHERE room_id = 'room_temp'",)
            .execute(&pool)
            .await
            .is_err(),
        "temporary room must not allow backup_excluded = 0"
    );
    assert!(
        sqlx::query(
            "UPDATE room_settings SET durable_memory_enabled = 1 WHERE room_id = 'room_temp'",
        )
        .execute(&pool)
        .await
        .is_err(),
        "temporary room must not allow durable_memory_enabled = 1 before promotion"
    );
    assert!(
        sqlx::query("UPDATE room_settings SET expires_at = NULL WHERE room_id = 'room_temp'",)
            .execute(&pool)
            .await
            .is_err(),
        "temporary room must require expires_at"
    );

    // 5. Tombstones store ONLY non-content metadata (`room_id`, `expired_at`, `purged_at`, `policy_reason`).
    let tombstone_columns: Vec<String> =
        sqlx::query_scalar("SELECT name FROM pragma_table_info('room_tombstones') ORDER BY cid")
            .fetch_all(&pool)
            .await
            .expect("inspect room_tombstones columns");
    assert_eq!(
        tombstone_columns,
        vec!["room_id", "expired_at", "purged_at", "policy_reason"]
    );
    sqlx::query(
        "INSERT INTO room_tombstones (room_id, expired_at, purged_at, policy_reason)
         VALUES ('room_temp', '2026-01-11T09:00:00Z', NULL, 'temporary_room_ttl_expired')",
    )
    .execute(&pool)
    .await
    .expect("insert pending-purge tombstone");
    sqlx::query(
        "UPDATE room_tombstones SET purged_at = '2026-01-11T09:15:00Z'
         WHERE room_id = 'room_temp'",
    )
    .execute(&pool)
    .await
    .expect("record tombstone purge completion");
    assert!(
        sqlx::query("UPDATE room_tombstones SET purged_at = NULL WHERE room_id = 'room_temp'")
            .execute(&pool)
            .await
            .is_err(),
        "purged_at must not revert to NULL"
    );
    assert!(
        sqlx::query(
            "UPDATE room_tombstones SET expired_at = '2026-01-12T00:00:00Z' WHERE room_id = 'room_temp'",
        )
        .execute(&pool)
        .await
        .is_err(),
        "tombstone expired_at must be immutable"
    );

    pool.close().await;
}

#[tokio::test]
async fn threading_turns_runs_handoffs_mandates_fts5_pins_read_state_and_drafts_enforce_invariants()
{
    let dir = TestDir::new("relations");
    let path = dir.path().join("relations.sqlite3");
    let pool = startup::open_local(&path, false)
        .await
        .expect("open v4 store");
    seed_v4_principals_and_rooms(&pool).await;

    // Messages + one-level root/parent threading.
    sqlx::query(
        "INSERT INTO room_messages (
             contribution_id, room_id, room_seq, message_order, author_principal_id,
             contribution_kind, title, body, summary, created_at
         ) VALUES (
             'ctb_root', 'room_alpha', 1, 1, 'prn_owner',
             'message', '', 'Assess Q4 concentration risk.', 'Assess Q4 concentration risk.',
             '2026-01-10T09:01:00Z'
         )",
    )
    .execute(&pool)
    .await
    .expect("insert root message");
    sqlx::query(
        "INSERT INTO room_messages (
             contribution_id, room_id, room_seq, message_order, author_principal_id,
             contribution_kind, title, body, summary,
             root_contribution_id, parent_contribution_id, created_at
         ) VALUES (
             'ctb_reply1', 'room_alpha', 2, 2, 'bot_quill',
             'dispatch', 'QUILL Brief', 'Top 3 names exceed 42%.', 'Top 3 names exceed 42%.',
             'ctb_root', 'ctb_root', '2026-01-10T09:02:00Z'
         )",
    )
    .execute(&pool)
    .await
    .expect("insert direct reply");
    // Reply-to-reply pointing root to ctb_reply1 instead of ctb_root must fail closed (D008).
    assert!(
        sqlx::query(
            "INSERT INTO room_messages (
                 contribution_id, room_id, room_seq, message_order, author_principal_id,
                 contribution_kind, body, root_contribution_id, parent_contribution_id, created_at
             ) VALUES (
                 'ctb_bad_nested', 'room_alpha', 3, 3, 'prn_owner',
                 'message', 'Nested attempt', 'ctb_reply1', 'ctb_reply1', '2026-01-10T09:03:00Z'
             )",
        )
        .execute(&pool)
        .await
        .is_err(),
        "reply-to-reply must preserve original root_contribution_id"
    );
    sqlx::query(
        "INSERT INTO room_messages (
             contribution_id, room_id, room_seq, message_order, author_principal_id,
             contribution_kind, body, root_contribution_id, parent_contribution_id, created_at
         ) VALUES (
             'ctb_reply2', 'room_alpha', 3, 3, 'prn_owner',
             'message', 'What would change that conclusion?', 'ctb_root', 'ctb_reply1',
             '2026-01-10T09:03:00Z'
         )",
    )
    .execute(&pool)
    .await
    .expect("reply-to-reply preserving original root succeeds");

    // Mandate versions: only one 'current' per room, immutable content.
    sqlx::query(
        "INSERT INTO room_mandate_versions (
             artifact_id, room_id, version, status, risk_band, horizon, coverage,
             summary, created_by_principal_id, created_at
         ) VALUES (
             'mnd_v1', 'room_alpha', 1, 'current', 'moderate', '12m', 'us_equities',
             'Max 15% single-name weight.', 'prn_owner', '2026-01-10T09:00:30Z'
         )",
    )
    .execute(&pool)
    .await
    .expect("insert mandate v1");
    assert!(
        sqlx::query(
            "INSERT INTO room_mandate_versions (
                 artifact_id, room_id, version, status, risk_band, summary,
                 created_by_principal_id, created_at
             ) VALUES (
                 'mnd_v2_dup', 'room_alpha', 2, 'current', 'strict', 'Duplicate current',
                 'prn_owner', '2026-01-10T09:04:00Z'
             )",
        )
        .execute(&pool)
        .await
        .is_err(),
        "only one mandate version may be current per room"
    );
    assert!(
        sqlx::query(
            "UPDATE room_mandate_versions SET summary = 'Rewritten' WHERE artifact_id = 'mnd_v1'"
        )
        .execute(&pool)
        .await
        .is_err(),
        "committed mandate version content must be immutable"
    );

    // Turns: bot initiator rejected; human initiator accepted; re-brief link attached.
    assert!(
        sqlx::query(
            "INSERT INTO room_turns (
                 turn_id, room_id, initiator_principal_id, trigger_contribution_id,
                 root_contribution_id, status, input_cutoff_seq, policy_revision,
                 roster_revision, planned_bot_principal_ids_json,
                 max_bot_replies, max_handoff_hops, max_runs, max_tool_calls,
                 token_budget, run_timeout_seconds, created_at, updated_at
             ) VALUES (
                 'trn_bot_bad', 'room_alpha', 'bot_quill', 'ctb_root', 'ctb_root',
                 'queued', 1, 0, 0, '[\"bot_vigil\"]',
                 3, 2, 6, 16, 32000, 60, '2026-01-10T09:01:00Z', '2026-01-10T09:01:00Z'
             )",
        )
        .execute(&pool)
        .await
        .is_err(),
        "bot principal must not initiate a turn"
    );
    sqlx::query(
        "INSERT INTO room_turns (
             turn_id, room_id, initiator_principal_id, trigger_contribution_id,
             root_contribution_id, status, input_cutoff_seq, policy_revision,
             roster_revision, mandate_version_id, planned_bot_principal_ids_json,
             max_bot_replies, max_handoff_hops, max_runs, max_tool_calls,
             token_budget, run_timeout_seconds, created_at, updated_at
         ) VALUES (
             'trn_01', 'room_alpha', 'prn_owner', 'ctb_root', 'ctb_root',
             'running', 1, 0, 0, 'mnd_v1', '[\"bot_quill\",\"bot_vigil\"]',
             3, 2, 6, 16, 32000, 60, '2026-01-10T09:01:00Z', '2026-01-10T09:01:00Z'
         )",
    )
    .execute(&pool)
    .await
    .expect("insert valid human-initiated turn");
    sqlx::query(
        "INSERT INTO room_rebrief_links (
             rebrief_id, room_id, source_briefing_artifact_id, mandate_artifact_id,
             turn_id, changed_inputs_json, created_by_principal_id, created_at
         ) VALUES (
             'rbr_01', 'room_alpha', 'art_brief_00', 'mnd_v1', 'trn_01',
             '[\"risk_band\"]', 'prn_owner', '2026-01-10T09:01:00Z'
         )",
    )
    .execute(&pool)
    .await
    .expect("insert valid rebrief link");

    // Bot runs: one active (running/awaiting_approval) per bot per room, queued allowed, other bot/room independent.
    sqlx::query(
        "INSERT INTO room_bot_runs (
             run_id, turn_id, room_id, bot_principal_id, status, revision,
             execution_generation, hop_depth, input_cutoff_seq, started_at, created_at
         ) VALUES (
             'run_quill_1', 'trn_01', 'room_alpha', 'bot_quill', 'running', 1,
             1, 0, 1, '2026-01-10T09:01:01Z', '2026-01-10T09:01:00Z'
         )",
    )
    .execute(&pool)
    .await
    .expect("insert active run for bot_quill");
    assert!(
        sqlx::query(
            "INSERT INTO room_bot_runs (
                 run_id, turn_id, room_id, bot_principal_id, status, revision,
                 execution_generation, hop_depth, input_cutoff_seq, started_at, created_at
             ) VALUES (
                 'run_quill_overlap', 'trn_01', 'room_alpha', 'bot_quill', 'awaiting_approval', 1,
                 1, 0, 1, '2026-01-10T09:01:02Z', '2026-01-10T09:01:02Z'
             )",
        )
        .execute(&pool)
        .await
        .is_err(),
        "second active run for same bot in same room must fail partial unique index"
    );
    sqlx::query(
        "INSERT INTO room_bot_runs (
             run_id, turn_id, room_id, bot_principal_id, status, revision,
             execution_generation, queue_position, hop_depth, input_cutoff_seq, created_at
         ) VALUES (
             'run_quill_queued', 'trn_01', 'room_alpha', 'bot_quill', 'queued', 1,
             1, 1, 0, 1, '2026-01-10T09:01:03Z'
         )",
    )
    .execute(&pool)
    .await
    .expect("queued run for same bot succeeds");
    sqlx::query(
        "INSERT INTO room_bot_runs (
             run_id, turn_id, room_id, bot_principal_id, status, revision,
             execution_generation, parent_run_id, hop_depth, input_cutoff_seq, started_at, created_at
         ) VALUES (
             'run_vigil_1', 'trn_01', 'room_alpha', 'bot_vigil', 'running', 1,
             1, 'run_quill_1', 1, 1, '2026-01-10T09:01:04Z', '2026-01-10T09:01:04Z'
         )",
    )
    .execute(&pool)
    .await
    .expect("parallel run for distinct bot succeeds");

    // Handoff: self-handoff rejected; valid bot-to-bot handoff succeeds.
    assert!(
        sqlx::query(
            "INSERT INTO room_handoffs (
                 handoff_id, turn_id, room_id, requester_principal_id, target_principal_id,
                 task, parent_run_id, originating_message_id, hop_depth, status, created_at
             ) VALUES (
                 'hnd_self', 'trn_01', 'room_alpha', 'bot_quill', 'bot_quill',
                 'Self loop', 'run_quill_1', 'ctb_root', 1, 'accepted', '2026-01-10T09:01:04Z'
             )",
        )
        .execute(&pool)
        .await
        .is_err(),
        "self-handoff must fail closed"
    );
    sqlx::query(
        "INSERT INTO room_handoffs (
             handoff_id, turn_id, room_id, requester_principal_id, target_principal_id,
             task, parent_run_id, originating_message_id, child_run_id, hop_depth, status, created_at
         ) VALUES (
             'hnd_01', 'trn_01', 'room_alpha', 'bot_quill', 'bot_vigil',
             'Check exposure limits', 'run_quill_1', 'ctb_root', 'run_vigil_1',
             1, 'accepted', '2026-01-10T09:01:04Z'
         )",
    )
    .execute(&pool)
    .await
    .expect("valid bot-to-bot handoff succeeds");
    assert!(
        sqlx::query(
            "UPDATE room_handoffs SET requester_principal_id = 'prn_owner'
             WHERE handoff_id = 'hnd_01'",
        )
        .execute(&pool)
        .await
        .is_err(),
        "handoff requester principal must be immutable on update"
    );
    assert!(
        sqlx::query("UPDATE room_handoffs SET hop_depth = 2 WHERE handoff_id = 'hnd_01'")
            .execute(&pool)
            .await
            .is_err(),
        "handoff hop_depth must be immutable on update"
    );
    sqlx::query(
        "UPDATE room_handoffs SET status = 'completed', result_contribution_id = 'ctb_reply1'
         WHERE handoff_id = 'hnd_01'",
    )
    .execute(&pool)
    .await
    .expect("handoff status and result_contribution_id transition succeeds");

    // FTS5 search index stays synced on insert, update, and delete (purge).
    sqlx::query(
        "INSERT INTO room_search_documents (
             hit_id, room_id, kind, entity_id, room_seq, author_principal_id,
             author_display_name, title, body, created_at
         ) VALUES (
             'hit_01', 'room_alpha', 'message', 'ctb_reply1', 2, 'bot_quill',
             'QUILL', 'QUILL Brief', 'Top 3 names exceed concentration cap.', '2026-01-10T09:02:00Z'
         )",
    )
    .execute(&pool)
    .await
    .expect("insert searchable document");
    let matched: Vec<String> = sqlx::query_scalar(
        "SELECT d.entity_id
         FROM room_search_fts AS f
         JOIN room_search_documents AS d ON d.doc_id = f.rowid
         WHERE room_search_fts MATCH 'concentration'
           AND d.room_id = 'room_alpha'
           AND d.room_seq >= 2",
    )
    .fetch_all(&pool)
    .await
    .expect("query FTS5 index");
    assert_eq!(matched, vec!["ctb_reply1".to_owned()]);

    sqlx::query("DELETE FROM room_search_documents WHERE room_id = 'room_alpha'")
        .execute(&pool)
        .await
        .expect("purge room search documents");
    let remaining_hits: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM room_search_fts WHERE room_search_fts MATCH 'concentration'",
    )
    .fetch_one(&pool)
    .await
    .expect("count FTS5 hits after delete");
    assert_eq!(
        remaining_hits, 0,
        "deleting documents must clear FTS5 tokens"
    );

    // Pins: non-owner shared room pin fails closed; owner room pin and personal pin succeed.
    assert!(
        sqlx::query(
            "INSERT INTO room_pins (
                 pin_id, room_id, scope, owner_principal_id, target_kind, target_id,
                 target_seq, created_by_principal_id, created_at
             ) VALUES (
                 'pin_bad', 'room_alpha', 'room', NULL, 'contribution', 'ctb_reply1',
                 2, 'prn_member', '2026-01-10T09:05:00Z'
             )",
        )
        .execute(&pool)
        .await
        .is_err(),
        "non-owner must not create shared room pin"
    );
    sqlx::query(
        "INSERT INTO room_pins (
             pin_id, room_id, scope, owner_principal_id, target_kind, target_id,
             target_seq, label, created_by_principal_id, created_at
         ) VALUES
             ('pin_room', 'room_alpha', 'room', NULL, 'contribution', 'ctb_reply1',
              2, 'Key brief', 'prn_owner', '2026-01-10T09:05:00Z'),
             ('pin_personal', 'room_alpha', 'personal', 'prn_member', 'contribution', 'ctb_reply1',
              2, 'Follow up', 'prn_member', '2026-01-10T09:05:30Z')",
    )
    .execute(&pool)
    .await
    .expect("owner shared pin and member personal pin succeed");

    // Read state (monotonic) & drafts.
    sqlx::query(
        "INSERT INTO room_read_states (
             room_id, principal_id, last_read_seq, reading_position_contribution_id,
             unread_replies, unread_mentions, unread_approvals, revision, updated_at
         ) VALUES (
             'room_alpha', 'prn_owner', 2, 'ctb_reply1', 1, 0, 0, 1, '2026-01-10T09:06:00Z'
         )",
    )
    .execute(&pool)
    .await
    .expect("insert read state");
    assert!(
        sqlx::query(
            "UPDATE room_read_states SET last_read_seq = 1, revision = 2
             WHERE room_id = 'room_alpha' AND principal_id = 'prn_owner'",
        )
        .execute(&pool)
        .await
        .is_err(),
        "read cursor must not regress"
    );
    sqlx::query(
        "INSERT INTO room_drafts (
             room_id, principal_id, body, parent_contribution_id, addressing_json, updated_at
         ) VALUES (
             'room_alpha', 'prn_owner', 'Draft question for @vigil', 'ctb_reply1',
             '{\"mode\":\"explicit_selection\",\"selected_principal_ids\":[\"bot_vigil\"]}',
             '2026-01-10T09:06:30Z'
         )",
    )
    .execute(&pool)
    .await
    .expect("insert room draft");

    pool.close().await;
}

#[tokio::test]
async fn missing_extra_or_tampered_v4_schema_objects_fail_closed_without_modifying_database() {
    let cases: &[(&str, &str)] = &[
        ("missing-v4-table", "DROP TABLE room_tombstones;"),
        (
            "missing-v4-trigger",
            "DROP TRIGGER room_turns_initiator_is_human;",
        ),
        (
            "missing-v4-index",
            "DROP INDEX room_bot_runs_one_active_per_bot_room_idx;",
        ),
        ("missing-fts5-table", "DROP TABLE room_search_fts;"),
        (
            "extra-v4-table",
            "CREATE TABLE shadow_room_leak (room_id TEXT NOT NULL, secret_body TEXT NOT NULL);",
        ),
        (
            "extra-v4-index",
            "CREATE INDEX extra_room_drafts_idx ON room_drafts(updated_at);",
        ),
        (
            "tampered-tombstone-content-column",
            "DROP TABLE room_tombstones;
             CREATE TABLE room_tombstones (
                 room_id TEXT NOT NULL PRIMARY KEY,
                 expired_at TEXT NOT NULL,
                 purged_at TEXT,
                 policy_reason TEXT NOT NULL,
                 leaked_title TEXT
             );",
        ),
        (
            "tampered-v4-trigger-noop",
            "DROP TRIGGER room_pins_room_scope_requires_owner_insert;
             CREATE TRIGGER room_pins_room_scope_requires_owner_insert
             BEFORE INSERT ON room_pins
             BEGIN SELECT 1; END;",
        ),
        (
            "tampered-v4-migration-checksum",
            "UPDATE terminalq_schema_migrations SET checksum = zeroblob(32) WHERE version = 4;",
        ),
    ];

    for (label, tamper_sql) in cases {
        let dir = TestDir::new(label);
        let store_path = dir.path().join("store.sqlite3");
        let initialized = startup::open_local(&store_path, true)
            .await
            .expect("initialize clean v4 store");
        initialized.close().await;

        // Return database to rollback journal mode so raw file bytes capture the exact image.
        let tamper_pool = connect(&store_path, false).await;
        let mode: String = sqlx::query_scalar("PRAGMA journal_mode = DELETE")
            .fetch_one(&tamper_pool)
            .await
            .expect("switch to rollback journal");
        assert_eq!(mode, "delete");
        sqlx::raw_sql(tamper_sql)
            .execute(&tamper_pool)
            .await
            .unwrap_or_else(|err| panic!("apply tamper fixture {label}: {err}"));
        tamper_pool.close().await;

        let original_bytes = std::fs::read(&store_path).expect("snapshot tampered db bytes");

        // 1. startup::open_local must fail closed without mutating the database or creating WAL.
        let startup_err = startup::open_local(&store_path, false)
            .await
            .expect_err(&format!("{label}: startup::open_local must fail closed"));
        let startup_msg = startup_err.to_string();
        assert!(
            startup_msg.contains("incompatible") || startup_msg.contains("partial"),
            "{label}: unexpected startup error: {startup_msg}"
        );
        assert_eq!(
            std::fs::read(&store_path).expect("re-read db after rejected startup"),
            original_bytes,
            "{label}: startup rejection must not mutate the database"
        );
        assert!(
            !PathBuf::from(format!("{}-wal", store_path.display())).exists(),
            "{label}: startup rejection must not create a WAL sidecar"
        );

        // 2. migrations::inspect and migrations::migrate must also fail closed without mutating the DB.
        let inspect_pool = connect(&store_path, false).await;
        assert!(
            matches!(
                migrations::inspect(&inspect_pool).await,
                Err(MigrationError::IncompatibleSchema { .. })
            ),
            "{label}: migrations::inspect must reject tampered v4 schema"
        );
        assert!(
            matches!(
                migrations::migrate(&inspect_pool).await,
                Err(MigrationError::IncompatibleSchema { .. })
            ),
            "{label}: migrations::migrate must reject tampered v4 schema"
        );
        inspect_pool.close().await;

        assert_eq!(
            std::fs::read(&store_path).expect("re-read db after rejected migrate"),
            original_bytes,
            "{label}: migrations rejection must not mutate the database"
        );
    }
}
