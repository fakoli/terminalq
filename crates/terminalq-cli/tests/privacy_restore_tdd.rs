//! End-to-end TDD suite for `tq admin migrate|backup|restore`, encrypted
//! backups (`XChaCha20Poly1305` + `HKDF-SHA256`), 14-day rolling retention,
//! tamper rejection and fail-closed journal-reconciled restoration
//! (`terminalq-04-memory-services:T411`).

#![forbid(unsafe_code)]

use sqlx::Row;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use terminalq_cli::privacy_admin::{
    AdminOutput, execute_admin_with_broker, parse_admin_args, read_key_from_fd,
};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::policy::PolicyMode;
use terminalq_runtime::credential_broker::{CredentialBroker, SecretValue, VaultRef};
use terminalq_runtime::synthetic_vault::SyntheticVault;
use terminalq_store::STORE_SCHEMA_VERSION;
use terminalq_store::deletion_journal::{
    AppendJournalEntryRequest, DeletionCoordinator, JournalReasonCode, JournalTargetKind,
    PRIVACY_JOURNAL_FILENAME, PrivacyJournal, compute_resource_digest,
    default_journal_path_for_store,
};
use terminalq_store::encrypted_backup::{
    BackupMasterKey, CreateEncryptedBackupRequest, ENCRYPTED_BACKUP_AEAD, ENCRYPTED_BACKUP_KDF,
    create_encrypted_backup,
};
use terminalq_store::startup::{SEED_OWNER_PRINCIPAL_ID, SEED_ROOM_ID, open_local};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

const TEST_MASTER_KEY_STR: &str = "tq-t411-e2e-master-key-material-0123456789abcdef";
const SYNTHETIC_PORTFOLIO_CANARY: &str = "synth_fictional_portfolio_001";
const TEMP_ROOM_SECRET_CANARY: &str = "TEMP_ROOM_EPHEMERAL_CANARY_XYZ789";
const FORGOTTEN_MEMORY_CANARY: &str = "FORGOTTEN_MEM_CANARY_SECRET_112233";
const KEPT_MEMORY_TEXT: &str = "Keep maximum position weight under 7.5 percent";

struct TempWorkspace {
    root: PathBuf,
}

impl TempWorkspace {
    fn new(label: &str) -> Self {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "tq-privacy-restore-tdd-{label}-{}-{nonce}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&root).expect("create test workspace");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).expect("chmod 0700");
        }
        Self { root }
    }

    fn join(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn tq_bin() -> &'static str {
    env!("CARGO_BIN_EXE_tq")
}

fn run_tq(home: &Path, args: &[&str], stdin_bytes: Option<&[u8]>) -> Output {
    let mut cmd = Command::new(tq_bin());
    cmd.env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("TERMINALQ_HOME", home)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if stdin_bytes.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }
    let mut child = cmd.spawn().expect("spawn tq binary");
    if let Some(bytes) = stdin_bytes {
        let mut stdin = child.stdin.take().expect("child stdin");
        stdin.write_all(bytes).expect("write key to stdin");
        drop(stdin);
    }
    child.wait_with_output().expect("wait for tq binary")
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
}

async fn seed_rich_privacy_store(store_path: &Path) {
    if let Some(parent) = store_path.parent() {
        fs::create_dir_all(parent).expect("create store parent");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(parent, fs::Permissions::from_mode(0o700)).expect("chmod parent");
        }
    }
    let pool = open_local(store_path, true)
        .await
        .expect("open seeded local store");

    // 1. Add a bot principal for service grants & disclosure proposals.
    sqlx::query(
        "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at)
         VALUES ('bot_analyst', 'bot', 'Analyst Bot', '2026-06-01T09:00:00Z')",
    )
    .execute(&pool)
    .await
    .expect("insert bot principal");

    // 2. Active temporary room with sensitive message, search doc, and room-scoped memory.
    sqlx::query(
        "INSERT INTO rooms (id, owner_principal_id, title, created_at)
         VALUES ('room_temp_private_01', ?, 'Temporary Tax Session', '2026-06-01T09:10:00Z')",
    )
    .bind(SEED_OWNER_PRINCIPAL_ID)
    .execute(&pool)
    .await
    .expect("insert temporary room");

    sqlx::query(
        "UPDATE room_settings
         SET room_kind = 'temporary',
             room_status = 'active',
             purpose = 'Temporary confidential review',
             backup_excluded = 1,
             durable_memory_enabled = 0,
             temporary_ttl_hours = 24,
             purge_within_minutes = 60,
             expires_at = '2026-06-02T09:10:00Z',
             policy_revision = 1,
             updated_at = '2026-06-01T09:10:00Z'
         WHERE room_id = 'room_temp_private_01'",
    )
    .execute(&pool)
    .await
    .expect("mark room temporary");

    sqlx::query(
        "INSERT INTO room_messages (
             contribution_id, room_id, room_seq, message_order, author_principal_id,
             contribution_kind, body, created_at
         ) VALUES (
             'msg_temp_01', 'room_temp_private_01', 1, 1, ?,
             'message', ?, '2026-06-01T09:11:00Z'
         )",
    )
    .bind(SEED_OWNER_PRINCIPAL_ID)
    .bind(TEMP_ROOM_SECRET_CANARY)
    .execute(&pool)
    .await
    .expect("insert temp message");

    sqlx::query(
        "INSERT INTO room_search_documents (
             hit_id, room_id, kind, entity_id, room_seq,
             author_principal_id, author_display_name, title, body, created_at
         ) VALUES (
             'hit_temp_01', 'room_temp_private_01', 'message', 'msg_temp_01', 1,
             ?, 'Demo Owner', 'Temp', ?, '2026-06-01T09:11:00Z'
         )",
    )
    .bind(SEED_OWNER_PRINCIPAL_ID)
    .bind(TEMP_ROOM_SECRET_CANARY)
    .execute(&pool)
    .await
    .expect("insert temp search doc");

    // 3. Persistent memories: one kept, one later forgotten.
    sqlx::query(
        "INSERT INTO memories (
             memory_id, owner_principal_id, subject, content, scope, visibility,
             author_principal_id, capture_method, confidence, confirmation_status,
             status, excluded_from_recall, version, revision, policy_version,
             created_at, updated_at, updated_by_principal_id
         ) VALUES (
             'mem_keep_001', ?, 'Position Cap', ?,
             'user_private', 'owner_private', ?, 'explicit_user_save', 1.0, 'confirmed',
             'active', 0, 1, 1, 1,
             '2026-06-01T09:15:00Z', '2026-06-01T09:15:00Z', ?
         )",
    )
    .bind(SEED_OWNER_PRINCIPAL_ID)
    .bind(KEPT_MEMORY_TEXT)
    .bind(SEED_OWNER_PRINCIPAL_ID)
    .bind(SEED_OWNER_PRINCIPAL_ID)
    .execute(&pool)
    .await
    .expect("insert kept memory");

    sqlx::query(
        "INSERT INTO memories (
             memory_id, owner_principal_id, subject, content, scope, visibility,
             author_principal_id, capture_method, confidence, confirmation_status,
             status, excluded_from_recall, version, revision, policy_version,
             created_at, updated_at, updated_by_principal_id
         ) VALUES (
             'mem_forget_002', ?, 'Private Tax Lot', ?,
             'user_private', 'owner_private', ?, 'explicit_user_save', 1.0, 'confirmed',
             'active', 0, 1, 1, 1,
             '2026-06-01T09:16:00Z', '2026-06-01T09:16:00Z', ?
         )",
    )
    .bind(SEED_OWNER_PRINCIPAL_ID)
    .bind(FORGOTTEN_MEMORY_CANARY)
    .bind(SEED_OWNER_PRINCIPAL_ID)
    .bind(SEED_OWNER_PRINCIPAL_ID)
    .execute(&pool)
    .await
    .expect("insert memory to be forgotten");

    // Retained Brief snapshot citing `mem_forget_002`.
    let brief_snapshot = serde_json::json!({
        "room_id": SEED_ROOM_ID,
        "contributions": [{
            "id": "cnt_brief_001",
            "memory_citations": [{
                "citation_id": "cit_001",
                "memory_id": "mem_forget_002",
                "visibility": "owner_private",
                "subject": "Private Tax Lot",
                "excerpt": FORGOTTEN_MEMORY_CANARY
            }]
        }]
    })
    .to_string();
    sqlx::query(
        "INSERT INTO room_snapshots (room_id, revision, snapshot_json, updated_at)
         VALUES (?, 1, ?, '2026-06-01T09:20:00Z')",
    )
    .bind(SEED_ROOM_ID)
    .bind(&brief_snapshot)
    .execute(&pool)
    .await
    .expect("insert retained brief snapshot");

    // 4. Two service bindings with explicit bot/room grants and pending disclosures.
    //    - bnd_port_001 will be revoked in full after the backup.
    //    - bnd_watch_001 will stay connected, but its bot grant and room grant will be revoked.
    sqlx::query(
        "INSERT INTO service_bindings (
             binding_id, owner_principal_id, provider, account_ref, account_label,
             granted_scopes_json, read_only, status, vault_ref, vault_status,
             processing_policy_json, created_at, updated_at
         ) VALUES (
             'bnd_port_001', ?, 'portfolio', 'synth-acct-core-01',
             'Synthetic Core Portfolio (Read-Only)',
             '[\"portfolio:read\"]', 1, 'connected', 'vlt_synth_portfolio_001', 'available',
             '{\"local_only\":true}', '2026-06-01T09:25:00Z', '2026-06-01T09:25:00Z'
         )",
    )
    .bind(SEED_OWNER_PRINCIPAL_ID)
    .execute(&pool)
    .await
    .expect("insert portfolio binding");

    sqlx::query(
        "INSERT INTO service_bindings (
             binding_id, owner_principal_id, provider, account_ref, account_label,
             granted_scopes_json, read_only, status, vault_ref, vault_status,
             processing_policy_json, created_at, updated_at
         ) VALUES (
             'bnd_watch_001', ?, 'watchlist', 'synth-watch-01',
             'Synthetic Watchlist Feed (Read-Only)',
             '[\"watchlist:read\"]', 1, 'connected', 'vlt_synth_watchlist_001', 'available',
             '{\"local_only\":true}', '2026-06-01T09:26:00Z', '2026-06-01T09:26:00Z'
         )",
    )
    .bind(SEED_OWNER_PRINCIPAL_ID)
    .execute(&pool)
    .await
    .expect("insert watchlist binding");

    for (binding_id, scopes) in [
        ("bnd_port_001", "[\"portfolio:read\"]"),
        ("bnd_watch_001", "[\"watchlist:read\"]"),
    ] {
        sqlx::query(
            "INSERT INTO service_binding_bot_grants (
                 binding_id, bot_id, granted_scopes_json, granted_by_principal_id,
                 policy_version, created_at, updated_at
             ) VALUES (?, 'bot_analyst', ?, ?, 1, '2026-06-01T09:27:00Z', '2026-06-01T09:27:00Z')",
        )
        .bind(binding_id)
        .bind(scopes)
        .bind(SEED_OWNER_PRINCIPAL_ID)
        .execute(&pool)
        .await
        .expect("insert bot grant");

        sqlx::query(
            "INSERT INTO service_binding_room_grants (
                 binding_id, room_id, granted_by_principal_id, policy_version, created_at
             ) VALUES (?, ?, ?, 1, '2026-06-01T09:27:00Z')",
        )
        .bind(binding_id)
        .bind(SEED_ROOM_ID)
        .bind(SEED_OWNER_PRINCIPAL_ID)
        .execute(&pool)
        .await
        .expect("insert room grant");
    }

    // Pending disclosure proposal tied to bnd_watch_001 + bot_analyst.
    sqlx::query(
        "INSERT INTO disclosure_proposals (
             disclosure_id, owner_principal_id, requester_bot_id, requester_display_name,
             initiating_principal_id, source_binding_id, source_run_id, destination_room_id,
             audience_scope, proposed_summary, content_sha256, non_recallable_notice,
             processing_destination_json, policy_version, status, revision, expires_at,
             created_at, updated_at
         ) VALUES (
             'dsc_pending_001', ?, 'bot_analyst', 'Analyst Bot', ?,
             'bnd_watch_001', 'run_001', ?, 'room_members',
             'Proposed watchlist sector summary',
             '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef',
             'Published room disclosures cannot be recalled.',
             '{\"kind\":\"local_router\"}', 1, 'pending', 1, '2026-06-10T00:00:00Z',
             '2026-06-01T09:28:00Z', '2026-06-01T09:28:00Z'
         )",
    )
    .bind(SEED_OWNER_PRINCIPAL_ID)
    .bind(SEED_OWNER_PRINCIPAL_ID)
    .bind(SEED_ROOM_ID)
    .execute(&pool)
    .await
    .expect("insert pending disclosure");

    pool.close().await;
}

// ============================================================================
// 1. CLI backup create/verify/prune + tamper rejection + zero canaries + WAL
// ============================================================================

#[tokio::test]
async fn cli_backup_create_verify_prune_and_tamper_rejection() {
    let ws = TempWorkspace::new("cli-backup");
    let home = ws.join("home");
    let store_path = home.join("synthetic").join("store.sqlite3");
    seed_rich_privacy_store(&store_path).await;

    // Keep an active WAL writer open briefly while writing a new WAL frame so
    // `tq admin backup create` proves consistent SQLite WAL capture.
    let wal_pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(&store_path)
                .foreign_keys(true)
                .journal_mode(SqliteJournalMode::Wal),
        )
        .await
        .expect("open wal pool");
    sqlx::query(
        "INSERT INTO memories (
             memory_id, owner_principal_id, subject, content, scope, visibility,
             author_principal_id, capture_method, confidence, confirmation_status,
             status, excluded_from_recall, version, revision, policy_version,
             created_at, updated_at, updated_by_principal_id
         ) VALUES (
             'mem_wal_live_003', ?, 'WAL Committed Note', 'WAL_COMMITTED_PERSISTENT_ROW',
             'user_private', 'owner_private', ?, 'explicit_user_save', 1.0, 'confirmed',
             'active', 0, 1, 1, 1,
             '2026-06-01T09:30:00Z', '2026-06-01T09:30:00Z', ?
         )",
    )
    .bind(SEED_OWNER_PRINCIPAL_ID)
    .bind(SEED_OWNER_PRINCIPAL_ID)
    .bind(SEED_OWNER_PRINCIPAL_ID)
    .execute(&wal_pool)
    .await
    .expect("write wal row");

    let backup_dir = home.join("synthetic").join("backups");
    let old_archive = backup_dir.join("backup-old.tqbak");
    let fresh_archive = backup_dir.join("backup-fresh.tqbak");

    let create_old = run_tq(
        &home,
        &[
            "admin",
            "backup",
            "create",
            "--mode",
            "synthetic",
            "--output",
            old_archive.to_str().unwrap(),
            "--key-stdin",
            "--retention-days",
            "14",
            "--now",
            "2026-06-01T12:00:00Z",
            "--json",
        ],
        Some(TEST_MASTER_KEY_STR.as_bytes()),
    );
    wal_pool.close().await;

    assert!(
        create_old.status.success(),
        "backup create failed: {}",
        String::from_utf8_lossy(&create_old.stderr)
    );
    let stdout_text = String::from_utf8_lossy(&create_old.stdout);
    // Key material must NEVER appear in stdout/stderr.
    assert!(!stdout_text.contains(TEST_MASTER_KEY_STR));
    assert!(!String::from_utf8_lossy(&create_old.stderr).contains(TEST_MASTER_KEY_STR));

    let created_json: serde_json::Value =
        serde_json::from_str(&stdout_text).expect("valid create JSON");
    assert_eq!(created_json["command"], "backup_create");
    assert_eq!(created_json["aead"], ENCRYPTED_BACKUP_AEAD);
    assert_eq!(created_json["kdf"], ENCRYPTED_BACKUP_KDF);
    assert_eq!(created_json["schema_version"], STORE_SCHEMA_VERSION);
    assert_eq!(created_json["excluded_temporary_rooms"], 1);
    assert_eq!(created_json["retention_days"], 14);
    assert_eq!(created_json["verified"], true);

    // Check 0600 permissions & absence of canary/plaintext bytes on disk.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::symlink_metadata(&old_archive)
            .expect("archive meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }
    let raw_archive = fs::read(&old_archive).expect("read archive");
    assert!(!contains_subslice(
        &raw_archive,
        SYNTHETIC_PORTFOLIO_CANARY.as_bytes()
    ));
    assert!(!contains_subslice(
        &raw_archive,
        TEMP_ROOM_SECRET_CANARY.as_bytes()
    ));
    assert!(!contains_subslice(
        &raw_archive,
        b"WAL_COMMITTED_PERSISTENT_ROW"
    ));

    // Verify succeeds with matching key over stdin.
    let verify_ok = run_tq(
        &home,
        &[
            "admin",
            "backup",
            "verify",
            "--mode",
            "synthetic",
            "--backup",
            old_archive.to_str().unwrap(),
            "--key-stdin",
            "--json",
        ],
        Some(TEST_MASTER_KEY_STR.as_bytes()),
    );
    assert!(
        verify_ok.status.success(),
        "backup verify failed: {}",
        String::from_utf8_lossy(&verify_ok.stderr)
    );
    let verify_json: serde_json::Value =
        serde_json::from_slice(&verify_ok.stdout).expect("valid verify JSON");
    assert_eq!(verify_json["sqlite_integrity_ok"], true);
    assert_eq!(verify_json["temporary_rooms_excluded_ok"], true);
    assert_eq!(verify_json["credential_canary_free"], true);

    // Tamper one byte of the archive -> `tq admin backup verify` MUST reject it!
    let tampered_path = ws.join("tampered.tqbak");
    let mut tampered_bytes = raw_archive.clone();
    let mid = tampered_bytes.len() - 8;
    tampered_bytes[mid] ^= 0x42;
    fs::write(&tampered_path, &tampered_bytes).expect("write tampered");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tampered_path, fs::Permissions::from_mode(0o600))
            .expect("chmod tampered");
    }
    let verify_tampered = run_tq(
        &home,
        &[
            "admin",
            "backup",
            "verify",
            "--mode",
            "synthetic",
            "--backup",
            tampered_path.to_str().unwrap(),
            "--key-stdin",
            "--json",
        ],
        Some(TEST_MASTER_KEY_STR.as_bytes()),
    );
    assert!(!verify_tampered.status.success());
    let err_json: serde_json::Value =
        serde_json::from_slice(&verify_tampered.stderr).expect("error JSON");
    assert_eq!(err_json["error"]["code"], "authentication_failed");

    // Create a second fresher backup (day 10) and prune at day 16 -> old pruned, fresh retained.
    let create_fresh = run_tq(
        &home,
        &[
            "admin",
            "backup",
            "create",
            "--mode",
            "synthetic",
            "--output",
            fresh_archive.to_str().unwrap(),
            "--key-stdin",
            "--retention-days",
            "14",
            "--now",
            "2026-06-10T12:00:00Z",
            "--json",
        ],
        Some(TEST_MASTER_KEY_STR.as_bytes()),
    );
    assert!(create_fresh.status.success());

    let prune_out = run_tq(
        &home,
        &[
            "admin",
            "backup",
            "prune",
            "--mode",
            "synthetic",
            "--retention-days",
            "14",
            "--now",
            "2026-06-16T12:00:00Z",
            "--json",
        ],
        None,
    );
    assert!(
        prune_out.status.success(),
        "prune failed: {}",
        String::from_utf8_lossy(&prune_out.stderr)
    );
    let prune_json: serde_json::Value =
        serde_json::from_slice(&prune_out.stdout).expect("valid prune JSON");
    assert_eq!(prune_json["pruned_count"], 1);
    assert_eq!(prune_json["retained_count"], 1);
    assert!(!old_archive.exists());
    assert!(fresh_archive.exists());

    // Retention window exceeding the 14-day privacy cap (or 0) must fail closed.
    for bad_days in ["0", "15"] {
        let bad_prune = run_tq(
            &home,
            &[
                "admin",
                "backup",
                "prune",
                "--mode",
                "synthetic",
                "--retention-days",
                bad_days,
                "--json",
            ],
            None,
        );
        assert_eq!(bad_prune.status.code(), Some(2));
    }

    // Verify restoring the WAL-captured fresh backup retains the live WAL row.
    let journal_path = default_journal_path_for_store(&store_path);
    let journal = PrivacyJournal::open(&journal_path)
        .await
        .expect("open journal for wal verify");
    journal.close().await;
    let wal_restored = home.join("synthetic").join("wal-restored.sqlite3");
    let restore_wal = run_tq(
        &home,
        &[
            "admin",
            "restore",
            "--mode",
            "synthetic",
            "--backup",
            fresh_archive.to_str().unwrap(),
            "--store",
            wal_restored.to_str().unwrap(),
            "--journal",
            journal_path.to_str().unwrap(),
            "--key-stdin",
            "--json",
        ],
        Some(TEST_MASTER_KEY_STR.as_bytes()),
    );
    assert!(
        restore_wal.status.success(),
        "wal restore failed: {}",
        String::from_utf8_lossy(&restore_wal.stderr)
    );
    let restored_wal_bytes = fs::read(&wal_restored).expect("read wal restored");
    assert!(contains_subslice(
        &restored_wal_bytes,
        b"WAL_COMMITTED_PERSISTENT_ROW"
    ));

    // Holding exclusive local ownership on target store causes restore to fail closed.
    let _held = terminalq_store::startup::acquire_local_ownership(&wal_restored)
        .expect("acquire ownership");
    let locked_restore = run_tq(
        &home,
        &[
            "admin",
            "restore",
            "--mode",
            "synthetic",
            "--backup",
            fresh_archive.to_str().unwrap(),
            "--store",
            wal_restored.to_str().unwrap(),
            "--journal",
            journal_path.to_str().unwrap(),
            "--key-stdin",
            "--json",
        ],
        Some(TEST_MASTER_KEY_STR.as_bytes()),
    );
    assert!(!locked_restore.status.success());
    let locked_err: serde_json::Value =
        serde_json::from_slice(&locked_restore.stderr).expect("locked err JSON");
    assert_eq!(locked_err["error"]["code"], "store_locked");
}

// ============================================================================
// 2. Key material rules: argv forbidden, CredentialBroker supported & fail-closed
// ============================================================================

#[tokio::test]
async fn key_material_rejects_argv_and_supports_credential_broker() {
    let ws = TempWorkspace::new("key-sources");
    let home = ws.join("home");
    let store_path = home.join("synthetic").join("store.sqlite3");
    seed_rich_privacy_store(&store_path).await;

    // CLI argv key flags must fail closed with exit code 2 and zero writes.
    for forbidden in [
        "--key",
        "--passphrase",
        "--password",
        "--secret",
        "--master-key",
    ] {
        let out = run_tq(
            &home,
            &[
                "admin",
                "backup",
                "create",
                "--mode",
                "synthetic",
                forbidden,
                TEST_MASTER_KEY_STR,
                "--json",
            ],
            None,
        );
        assert_eq!(out.status.code(), Some(2));
        let err_json: serde_json::Value =
            serde_json::from_slice(&out.stderr).expect("argv error JSON");
        assert_eq!(err_json["error"]["code"], "argv_key_forbidden");
        assert!(!String::from_utf8_lossy(&out.stderr).contains(TEST_MASTER_KEY_STR));
    }

    // CredentialBroker-backed key supply in synthetic mode (isolated SyntheticVault).
    let vault = SyntheticVault::with_fictional_defaults();
    let broker = CredentialBroker::synthetic(vault.clone());
    let owner = PrincipalId::parse(SEED_OWNER_PRINCIPAL_ID).expect("owner");
    let key_ref = VaultRef::parse("vlt_synth_backup_master_001").expect("vault ref");
    let secret = SecretValue::new(TEST_MASTER_KEY_STR).expect("secret");
    broker
        .store(&owner, &key_ref, &secret)
        .expect("store backup master key in synthetic vault");

    let archive_path = home
        .join("synthetic")
        .join("backups")
        .join("broker-key.tqbak");
    let create_cmd = parse_admin_args(&[
        "backup".to_owned(),
        "create".to_owned(),
        "--home".to_owned(),
        home.to_str().unwrap().to_owned(),
        "--mode".to_owned(),
        "synthetic".to_owned(),
        "--output".to_owned(),
        archive_path.to_str().unwrap().to_owned(),
        "--key-vault-ref".to_owned(),
        "vlt_synth_backup_master_001".to_owned(),
    ])
    .expect("parse create cmd");

    let created = execute_admin_with_broker(
        &create_cmd,
        Some(&broker),
        &[SYNTHETIC_PORTFOLIO_CANARY.to_owned()],
    )
    .await
    .expect("create backup via CredentialBroker");
    assert!(matches!(created, AdminOutput::BackupCreate(_)));

    // Lock the synthetic vault -> verify must fail closed with credential_store_unavailable.
    vault.set_locked(true);
    let verify_cmd = parse_admin_args(&[
        "backup".to_owned(),
        "verify".to_owned(),
        "--home".to_owned(),
        home.to_str().unwrap().to_owned(),
        "--mode".to_owned(),
        "synthetic".to_owned(),
        "--backup".to_owned(),
        archive_path.to_str().unwrap().to_owned(),
        "--key-vault-ref".to_owned(),
        "vlt_synth_backup_master_001".to_owned(),
    ])
    .expect("parse verify cmd");
    let locked_err = execute_admin_with_broker(&verify_cmd, Some(&broker), &[])
        .await
        .expect_err("locked vault must fail closed");
    assert_eq!(locked_err.code, "credential_store_unavailable");

    // Unlock vault -> verify succeeds.
    vault.set_locked(false);
    let verified = execute_admin_with_broker(&verify_cmd, Some(&broker), &[])
        .await
        .expect("verify via unlocked CredentialBroker");
    assert!(matches!(verified, AdminOutput::BackupVerify(_)));

    // Verify safe fd-based key supply (`--key-fd`, zero unsafe) and rejection of stdout/stderr fds.
    let key_file_path = ws.join("key-fd-source.txt");
    fs::write(&key_file_path, format!("{TEST_MASTER_KEY_STR}\n")).expect("write key file");
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        let key_file = fs::File::open(&key_file_path).expect("open key file");
        let loaded = read_key_from_fd(key_file.as_raw_fd() as u32).expect("read key from fd");
        assert_eq!(loaded.as_bytes(), TEST_MASTER_KEY_STR.as_bytes());
        assert!(read_key_from_fd(1).is_err());
        assert!(read_key_from_fd(2).is_err());
    }
    let parsed_fd = parse_admin_args(&[
        "backup".to_owned(),
        "verify".to_owned(),
        "--backup".to_owned(),
        archive_path.to_str().unwrap().to_owned(),
        "--key-fd".to_owned(),
        "3".to_owned(),
    ])
    .expect("parse --key-fd");
    assert!(!parsed_fd.json());
}

// ============================================================================
// 3. Full journal-reconciled restore + zero resurrection + fail-closed journal
// ============================================================================

#[tokio::test]
async fn cli_restore_reconciles_journal_prevents_resurrection_and_fails_closed_without_journal() {
    let ws = TempWorkspace::new("cli-restore");
    let home = ws.join("home");
    let store_path = home.join("synthetic").join("store.sqlite3");
    let journal_path = default_journal_path_for_store(&store_path);
    seed_rich_privacy_store(&store_path).await;

    // Take an encrypted backup BEFORE forgetting memory, expiring temp room,
    // revoking service binding or revoking bot/room grants.
    let backup_path = home
        .join("synthetic")
        .join("backups")
        .join("pre-revocation.tqbak");
    let create_out = run_tq(
        &home,
        &[
            "admin",
            "backup",
            "create",
            "--mode",
            "synthetic",
            "--output",
            backup_path.to_str().unwrap(),
            "--key-stdin",
            "--now",
            "2026-06-01T12:00:00Z",
            "--json",
        ],
        Some(TEST_MASTER_KEY_STR.as_bytes()),
    );
    assert!(
        create_out.status.success(),
        "backup create failed: {}",
        String::from_utf8_lossy(&create_out.stderr)
    );

    // 3a. Restore without privacy-journal.sqlite3 MUST fail closed without exposing snapshot!
    let unexposed_target = home.join("synthetic").join("unexposed-store.sqlite3");
    let missing_journal_out = run_tq(
        &home,
        &[
            "admin",
            "restore",
            "--mode",
            "synthetic",
            "--backup",
            backup_path.to_str().unwrap(),
            "--store",
            unexposed_target.to_str().unwrap(),
            "--key-stdin",
            "--json",
        ],
        Some(TEST_MASTER_KEY_STR.as_bytes()),
    );
    assert!(!missing_journal_out.status.success());
    let err_json: serde_json::Value =
        serde_json::from_slice(&missing_journal_out.stderr).expect("missing journal JSON");
    assert_eq!(err_json["error"]["code"], "missing_privacy_journal");
    assert!(!unexposed_target.exists());
    assert!(!journal_path.exists());

    // 3b. Record post-backup deletions & revocations in independent privacy-journal.sqlite3.
    let journal = PrivacyJournal::open(&journal_path)
        .await
        .expect("open independent privacy journal");
    let pool = open_local(&store_path, true).await.expect("reopen store");
    let coordinator =
        DeletionCoordinator::new(pool.clone(), journal.clone(), PolicyMode::Synthetic);

    coordinator
        .record_memory_forget_tombstone(
            SEED_OWNER_PRINCIPAL_ID,
            "mem_forget_002",
            "del_mem_forget_002",
            5,
            5,
            "2026-06-02T09:00:00Z",
        )
        .await
        .expect("record forgotten memory tombstone");
    coordinator
        .record_service_revocation(
            SEED_OWNER_PRINCIPAL_ID,
            "bnd_port_001",
            6,
            6,
            "2026-06-02T09:05:00Z",
        )
        .await
        .expect("record service binding revocation");
    coordinator
        .record_grant_revocation(
            SEED_OWNER_PRINCIPAL_ID,
            JournalTargetKind::BotGrant,
            "bnd_watch_001",
            "bot_analyst",
            7,
            7,
            "2026-06-02T09:06:00Z",
        )
        .await
        .expect("record bot grant revocation");
    coordinator
        .record_grant_revocation(
            SEED_OWNER_PRINCIPAL_ID,
            JournalTargetKind::RoomGrant,
            "bnd_watch_001",
            SEED_ROOM_ID,
            8,
            8,
            "2026-06-02T09:07:00Z",
        )
        .await
        .expect("record room grant revocation");
    journal
        .append_tombstone(AppendJournalEntryRequest {
            target_kind: JournalTargetKind::TemporaryRoom,
            target_id_digest: compute_resource_digest("room_temp_private_01"),
            owner_principal_digest: compute_resource_digest(SEED_OWNER_PRINCIPAL_ID),
            deletion_id: Some("del_temp_room_01".to_owned()),
            policy_version: 9,
            revocation_epoch: 9,
            reason_code: JournalReasonCode::TemporaryRoomExpired,
            recorded_at: "2026-06-02T09:10:00Z".to_owned(),
        })
        .await
        .expect("record temp room tombstone");
    pool.close().await;
    journal.close().await;

    // 3c. Cross-mode restore (synthetic archive into --mode live) MUST fail closed.
    let live_journal = home.join("live").join(PRIVACY_JOURNAL_FILENAME);
    let live_j = PrivacyJournal::open(&live_journal)
        .await
        .expect("open live journal");
    live_j.close().await;
    let mode_mismatch_out = run_tq(
        &home,
        &[
            "admin",
            "restore",
            "--mode",
            "live",
            "--backup",
            backup_path.to_str().unwrap(),
            "--key-stdin",
            "--json",
        ],
        Some(TEST_MASTER_KEY_STR.as_bytes()),
    );
    assert!(!mode_mismatch_out.status.success());
    let mismatch_json: serde_json::Value =
        serde_json::from_slice(&mode_mismatch_out.stderr).expect("mismatch JSON");
    assert_eq!(mismatch_json["error"]["code"], "mode_mismatch");
    assert!(!home.join("live").join("store.sqlite3").exists());

    // 3d. Run real `tq admin restore` into synthetic store with valid journal.
    let restore_out = run_tq(
        &home,
        &[
            "admin",
            "restore",
            "--mode",
            "synthetic",
            "--backup",
            backup_path.to_str().unwrap(),
            "--key-stdin",
            "--now",
            "2026-06-02T12:00:00Z",
            "--json",
        ],
        Some(TEST_MASTER_KEY_STR.as_bytes()),
    );
    assert!(
        restore_out.status.success(),
        "restore failed: {}",
        String::from_utf8_lossy(&restore_out.stderr)
    );
    let restore_json: serde_json::Value =
        serde_json::from_slice(&restore_out.stdout).expect("valid restore JSON");
    assert_eq!(restore_json["command"], "restore");
    assert_eq!(
        restore_json["restored_schema_version"],
        STORE_SCHEMA_VERSION
    );
    assert_eq!(restore_json["within_restore_sla"], true);
    assert_eq!(restore_json["reconciliation"]["memories_scrubbed"], 1);
    assert_eq!(
        restore_json["reconciliation"]["service_bindings_revoked"],
        1
    );
    assert_eq!(restore_json["reconciliation"]["bot_grants_revoked"], 2);
    assert_eq!(restore_json["reconciliation"]["room_grants_revoked"], 2);
    assert_eq!(restore_json["reconciliation"]["disclosures_invalidated"], 1);
    assert_eq!(
        restore_json["reconciliation"]["brief_citations_redacted"],
        1
    );

    // Inspect the restored SQLite file directly: zero forgotten memories,
    // zero expired temporary room content, zero revoked grants, preserved owner!
    let restored_bytes = fs::read(&store_path).expect("read restored store");
    assert!(!contains_subslice(
        &restored_bytes,
        FORGOTTEN_MEMORY_CANARY.as_bytes()
    ));
    assert!(!contains_subslice(
        &restored_bytes,
        TEMP_ROOM_SECRET_CANARY.as_bytes()
    ));
    assert!(!contains_subslice(
        &restored_bytes,
        SYNTHETIC_PORTFOLIO_CANARY.as_bytes()
    ));
    assert!(contains_subslice(
        &restored_bytes,
        KEPT_MEMORY_TEXT.as_bytes()
    ));

    let check_pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(&store_path)
                .read_only(true),
        )
        .await
        .expect("open restored store read-only");

    // Ownership preserved.
    let room_owner: String =
        sqlx::query_scalar("SELECT owner_principal_id FROM rooms WHERE id = ?")
            .bind(SEED_ROOM_ID)
            .fetch_one(&check_pool)
            .await
            .expect("room owner");
    assert_eq!(room_owner, SEED_OWNER_PRINCIPAL_ID);

    // Forgotten memory scrubbed and absent from FTS5.
    let mem_status: String =
        sqlx::query_scalar("SELECT status FROM memories WHERE memory_id = 'mem_forget_002'")
            .fetch_one(&check_pool)
            .await
            .expect("mem status");
    assert_eq!(mem_status, "forgotten");
    let fts_hits: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM memories_fts WHERE memories_fts MATCH 'FORGOTTEN_MEM_CANARY_SECRET_112233'",
    )
    .fetch_one(&check_pool)
    .await
    .expect("fts query");
    assert_eq!(fts_hits, 0);

    // Kept memory still active and searchable.
    let kept_status: String =
        sqlx::query_scalar("SELECT status FROM memories WHERE memory_id = 'mem_keep_001'")
            .fetch_one(&check_pool)
            .await
            .expect("kept status");
    assert_eq!(kept_status, "active");

    // Retained Brief citation redacted to `deleted` without deleting the Brief.
    let snapshot_json: String =
        sqlx::query_scalar("SELECT snapshot_json FROM room_snapshots WHERE room_id = ?")
            .bind(SEED_ROOM_ID)
            .fetch_one(&check_pool)
            .await
            .expect("snapshot");
    assert!(snapshot_json.contains("\"visibility\":\"deleted\""));
    assert!(!snapshot_json.contains(FORGOTTEN_MEMORY_CANARY));

    // Revoked binding is revoked; revoked bot/room grants are absent; pending disclosure invalidated.
    let bnd_row = sqlx::query(
        "SELECT status, vault_status FROM service_bindings WHERE binding_id = 'bnd_port_001'",
    )
    .fetch_one(&check_pool)
    .await
    .expect("binding row");
    assert_eq!(bnd_row.get::<String, _>("status"), "revoked");
    assert_eq!(bnd_row.get::<String, _>("vault_status"), "revoked");

    let bot_grant_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM service_binding_bot_grants")
            .fetch_one(&check_pool)
            .await
            .expect("bot grant count");
    assert_eq!(bot_grant_count, 0);

    let room_grant_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM service_binding_room_grants")
            .fetch_one(&check_pool)
            .await
            .expect("room grant count");
    assert_eq!(room_grant_count, 0);

    let disc_status: String = sqlx::query_scalar(
        "SELECT status FROM disclosure_proposals WHERE disclosure_id = 'dsc_pending_001'",
    )
    .fetch_one(&check_pool)
    .await
    .expect("disclosure status");
    assert_eq!(disc_status, "invalidated");

    // Owner policy_version & revocation_epoch advanced to at least journal high-water mark (9).
    let epoch_row = sqlx::query(
        "SELECT policy_version, revocation_epoch FROM privacy_policy_epochs WHERE owner_principal_id = ?",
    )
    .bind(SEED_OWNER_PRINCIPAL_ID)
    .fetch_one(&check_pool)
    .await
    .expect("epoch row");
    assert!(epoch_row.get::<i64, _>("policy_version") >= 9);
    assert!(epoch_row.get::<i64, _>("revocation_epoch") >= 9);

    check_pool.close().await;

    // 3e. Integrity-tampered privacy journal (insecure mode 0644 or broken chain) MUST fail closed!
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&journal_path, fs::Permissions::from_mode(0o644))
            .expect("loosen journal mode");
        let target_bad_mode = home.join("synthetic").join("should-not-exist-mode.sqlite3");
        let bad_mode_out = run_tq(
            &home,
            &[
                "admin",
                "restore",
                "--mode",
                "synthetic",
                "--backup",
                backup_path.to_str().unwrap(),
                "--store",
                target_bad_mode.to_str().unwrap(),
                "--journal",
                journal_path.to_str().unwrap(),
                "--key-stdin",
                "--json",
            ],
            Some(TEST_MASTER_KEY_STR.as_bytes()),
        );
        assert!(!bad_mode_out.status.success());
        let bad_json: serde_json::Value =
            serde_json::from_slice(&bad_mode_out.stderr).expect("bad mode JSON");
        assert_eq!(bad_json["error"]["code"], "untrustworthy_privacy_journal");
        assert!(!target_bad_mode.exists());
        fs::set_permissions(&journal_path, fs::Permissions::from_mode(0o600))
            .expect("restore journal mode");
    }

    // Tamper journal contents by dropping an append-only trigger -> fail closed!
    {
        let tamper_pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(SqliteConnectOptions::new().filename(&journal_path))
            .await
            .expect("open journal for tamper");
        sqlx::query("DROP TRIGGER journal_entries_append_only_delete")
            .execute(&tamper_pool)
            .await
            .expect("drop trigger");
        tamper_pool.close().await;
    }
    let target_tampered_journal = home
        .join("synthetic")
        .join("should-not-exist-tampered.sqlite3");
    let tampered_j_out = run_tq(
        &home,
        &[
            "admin",
            "restore",
            "--mode",
            "synthetic",
            "--backup",
            backup_path.to_str().unwrap(),
            "--store",
            target_tampered_journal.to_str().unwrap(),
            "--journal",
            journal_path.to_str().unwrap(),
            "--key-stdin",
            "--json",
        ],
        Some(TEST_MASTER_KEY_STR.as_bytes()),
    );
    assert!(!tampered_j_out.status.success());
    let tj_json: serde_json::Value =
        serde_json::from_slice(&tampered_j_out.stderr).expect("tampered journal JSON");
    assert_eq!(tj_json["error"]["code"], "untrustworthy_privacy_journal");
    assert!(!target_tampered_journal.exists());
}

// ============================================================================
// 4. `tq admin migrate` + restoring a pre-v6 encrypted backup migrates cleanly
// ============================================================================

#[tokio::test]
async fn cli_migrate_upgrades_v1_store_and_restore_migrates_older_encrypted_backup() {
    let ws = TempWorkspace::new("cli-migrate");
    let home = ws.join("home");
    let v1_store = home.join("synthetic").join("store.sqlite3");
    fs::create_dir_all(v1_store.parent().unwrap()).expect("create synthetic dir");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(
            v1_store.parent().unwrap(),
            fs::Permissions::from_mode(0o700),
        )
        .expect("chmod synthetic dir");
    }

    // Create a legacy v1 SQLite store with an explicit owner principal & room.
    let v1_sql = include_str!("../../terminalq-store/migrations/0001_initial.sql");
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(&v1_store)
                .create_if_missing(true)
                .foreign_keys(true),
        )
        .await
        .expect("create v1 store");
    sqlx::raw_sql(v1_sql)
        .execute(&pool)
        .await
        .expect("apply v1 schema");
    sqlx::query("PRAGMA user_version = 1")
        .execute(&pool)
        .await
        .expect("set v1 user_version");
    sqlx::query(
        "INSERT INTO principals (id, kind, display_name, created_at)
         VALUES ('prn_owner_human', 'human', 'Demo Owner', '2026-01-10T09:00:00Z')",
    )
    .execute(&pool)
    .await
    .expect("seed owner");
    sqlx::query(
        "INSERT INTO rooms (id, owner_principal_id, title, created_at)
         VALUES ('room_legacy_01', 'prn_owner_human', 'Legacy Room', '2026-01-10T09:00:00Z')",
    )
    .execute(&pool)
    .await
    .expect("seed legacy room");
    pool.close().await;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&v1_store, fs::Permissions::from_mode(0o600)).expect("chmod v1 store");
    }

    // Create an encrypted backup of the v1 store before migrating.
    let v1_backup = ws.join("v1-backup.tqbak");
    let master_key = BackupMasterKey::from_utf8_material(TEST_MASTER_KEY_STR).expect("key");
    let v1_receipt = create_encrypted_backup(
        &CreateEncryptedBackupRequest {
            source_store: v1_store.clone(),
            destination: v1_backup.clone(),
            mode: PolicyMode::Synthetic,
            retention_days: 14,
            created_at: chrono::DateTime::parse_from_rfc3339("2026-06-01T12:00:00Z")
                .unwrap()
                .with_timezone(&chrono::Utc),
            canary_markers: Vec::new(),
        },
        &master_key,
    )
    .await
    .expect("backup v1 store");
    assert_eq!(v1_receipt.schema_version, 1);

    // 4a. `tq admin migrate --check-only` reports compatible v1 needing migration.
    let check_out = run_tq(
        &home,
        &[
            "admin",
            "migrate",
            "--mode",
            "synthetic",
            "--check-only",
            "--json",
        ],
        None,
    );
    assert!(
        check_out.status.success(),
        "migrate check failed: {}",
        String::from_utf8_lossy(&check_out.stderr)
    );
    let check_json: serde_json::Value =
        serde_json::from_slice(&check_out.stdout).expect("check JSON");
    assert_eq!(check_json["from_version"], 1);
    assert_eq!(check_json["needs_migration"], true);
    assert_eq!(check_json["compatible"], true);

    // 4b. `tq admin migrate` upgrades v1 -> v6 preserving ownership and recovery backup.
    let migrate_out = run_tq(
        &home,
        &["admin", "migrate", "--mode", "synthetic", "--json"],
        None,
    );
    assert!(
        migrate_out.status.success(),
        "migrate failed: {}",
        String::from_utf8_lossy(&migrate_out.stderr)
    );
    let migrate_json: serde_json::Value =
        serde_json::from_slice(&migrate_out.stdout).expect("migrate JSON");
    assert_eq!(migrate_json["from_version"], 1);
    assert_eq!(migrate_json["to_version"], STORE_SCHEMA_VERSION);
    assert_eq!(migrate_json["needs_migration"], false);
    assert!(migrate_json["recovery_backup_path"].is_string());

    // 4c. Restoring the v1 encrypted backup against a valid current privacy journal
    // automatically migrates the staged snapshot v1 -> v6 before activation!
    let journal_path = default_journal_path_for_store(&v1_store);
    let journal = PrivacyJournal::open(&journal_path)
        .await
        .expect("open journal");
    journal.close().await;

    let restored_v1_target = home.join("synthetic").join("restored-from-v1.sqlite3");
    let restore_v1_out = run_tq(
        &home,
        &[
            "admin",
            "restore",
            "--mode",
            "synthetic",
            "--backup",
            v1_backup.to_str().unwrap(),
            "--store",
            restored_v1_target.to_str().unwrap(),
            "--journal",
            journal_path.to_str().unwrap(),
            "--key-stdin",
            "--json",
        ],
        Some(TEST_MASTER_KEY_STR.as_bytes()),
    );
    assert!(
        restore_v1_out.status.success(),
        "restore v1 backup failed: {}",
        String::from_utf8_lossy(&restore_v1_out.stderr)
    );
    let rv1_json: serde_json::Value =
        serde_json::from_slice(&restore_v1_out.stdout).expect("restore v1 JSON");
    assert_eq!(rv1_json["source_schema_version"], 1);
    assert_eq!(rv1_json["restored_schema_version"], STORE_SCHEMA_VERSION);
    assert_eq!(rv1_json["within_restore_sla"], true);

    let check_pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(&restored_v1_target)
                .read_only(true),
        )
        .await
        .expect("open restored v1->v6 store");
    let owner: String =
        sqlx::query_scalar("SELECT owner_principal_id FROM rooms WHERE id = 'room_legacy_01'")
            .fetch_one(&check_pool)
            .await
            .expect("legacy room owner preserved");
    assert_eq!(owner, "prn_owner_human");
    check_pool.close().await;

    // Confirm production startup (`open_local`) cleanly opens the migrated restored store.
    let reopened = open_local(&restored_v1_target, false)
        .await
        .expect("open_local must accept restored v1->v6 store");
    let room_title: String =
        sqlx::query_scalar("SELECT title FROM rooms WHERE id = 'room_legacy_01'")
            .fetch_one(&reopened)
            .await
            .expect("room title intact after open_local");
    assert_eq!(room_title, "Legacy Room");
    reopened.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn admin_backup_and_migrate_preserve_external_parent_dir_mode_and_serialize_concurrent_migrate()
 {
    use std::os::unix::fs::PermissionsExt;

    let ws = TempWorkspace::new("tq133-lock-chmod");
    let home = ws.join("home");
    let setup_out = run_tq(&home, &["setup", "--mode", "synthetic"], None);
    assert!(
        setup_out.status.success(),
        "setup failed: {}",
        String::from_utf8_lossy(&setup_out.stderr)
    );

    // 1. Pre-existing external 0755 directory must NOT be chmod'd to 0700 by `tq admin backup create --output`.
    let external_backup_dir = ws.join("external-shared-0755");
    fs::create_dir_all(&external_backup_dir).expect("create external backup dir");
    fs::set_permissions(&external_backup_dir, fs::Permissions::from_mode(0o755))
        .expect("set 0755 on external dir");
    let backup_file = external_backup_dir.join("export.tqbak");
    let backup_out = run_tq(
        &home,
        &[
            "admin",
            "backup",
            "create",
            "--mode",
            "synthetic",
            "--output",
            backup_file.to_str().unwrap(),
            "--key-stdin",
            "--json",
        ],
        Some(TEST_MASTER_KEY_STR.as_bytes()),
    );
    assert!(
        backup_out.status.success(),
        "backup create into external 0755 dir failed: {}",
        String::from_utf8_lossy(&backup_out.stderr)
    );
    let external_mode = fs::symlink_metadata(&external_backup_dir)
        .expect("stat external dir")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(
        external_mode, 0o755,
        "privacy_admin must never chmod external parent directory (expected 0755, got {:04o})",
        external_mode
    );
    let backup_file_mode = fs::symlink_metadata(&backup_file)
        .expect("stat backup file")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(
        backup_file_mode, 0o600,
        "backup archive file must remain 0600"
    );

    // 2. Pre-existing external 0755 directory passed via `tq admin migrate --store` also keeps 0755,
    //    and concurrent `tq admin migrate` invocations serialize cleanly under StoreMaintenanceLock.
    let external_store_dir = ws.join("external-store-0755");
    fs::create_dir_all(&external_store_dir).expect("create external store dir");
    fs::set_permissions(&external_store_dir, fs::Permissions::from_mode(0o755))
        .expect("set 0755 on external store dir");
    let external_store = external_store_dir.join("store.sqlite3");

    let home_a = home.clone();
    let store_a = external_store.to_str().unwrap().to_owned();
    let home_b = home.clone();
    let store_b = external_store.to_str().unwrap().to_owned();

    let handle_a = tokio::task::spawn_blocking(move || {
        run_tq(
            &home_a,
            &[
                "admin",
                "migrate",
                "--mode",
                "synthetic",
                "--store",
                &store_a,
                "--json",
            ],
            None,
        )
    });
    let handle_b = tokio::task::spawn_blocking(move || {
        run_tq(
            &home_b,
            &[
                "admin",
                "migrate",
                "--mode",
                "synthetic",
                "--store",
                &store_b,
                "--json",
            ],
            None,
        )
    });

    let (out_a, out_b) = tokio::join!(handle_a, handle_b);
    let out_a = out_a.expect("join migrate A");
    let out_b = out_b.expect("join migrate B");
    assert!(
        out_a.status.success(),
        "concurrent migrate A failed: {}",
        String::from_utf8_lossy(&out_a.stderr)
    );
    assert!(
        out_b.status.success(),
        "concurrent migrate B failed: {}",
        String::from_utf8_lossy(&out_b.stderr)
    );
    let store_dir_mode = fs::symlink_metadata(&external_store_dir)
        .expect("stat external store dir")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(
        store_dir_mode, 0o755,
        "privacy_admin migrate must never chmod external parent directory (expected 0755, got {:04o})",
        store_dir_mode
    );
}
