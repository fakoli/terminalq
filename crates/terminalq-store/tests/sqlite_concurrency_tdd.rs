//! TDD verification suite for `terminalq-08-spine-security-contracts:T803` (`TQ-112`, `TQ-138`):
//! - Primary SQLite pools (`startup::open_local`, `AtomicMutationStore::connect_lazy`,
//!   `PreferenceStore::open`) configure explicit `busy_timeout >= 5000ms`.
//! - Concurrent writers executing real WAL write transactions via direct
//!   `BEGIN IMMEDIATE` (including `UserRoomStateStore`, `AtomicMutationStore`, and
//!   `ServiceBindingStore`) wait cleanly within `busy_timeout` instead of failing
//!   immediately with `SQLITE_BUSY` (`database is locked`).
//! - Absent-row `revocation_epoch` defaults and service binding insert/revoke
//!   transitions remain strictly consistent (`INITIAL_REVOCATION_EPOCH == 1`) across
//!   `MemoryLifecycleStore`, `ServiceBindingStore`, `service_bindings`, and
//!   `privacy_policy_epochs`.

#![forbid(unsafe_code)]

use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use terminalq_domain::addressing::AddressingMode;
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::ids::{EventId, IdempotencyKey, Revision};
use terminalq_domain::membership::{HistoryBoundaryMode, RoomMembershipRole};
use terminalq_domain::policy::{
    CallerIdentity, CallerResolutionInput, OperationKind, PolicyMode, PolicyService, PrincipalRole,
    ProtectedSurface, ResolvedCaller,
};
use terminalq_domain::room::{ResourceId, RoomId};
use terminalq_domain::room_policy::RoomKind;
use terminalq_store::idempotency::RequestFingerprint;
use terminalq_store::membership::{
    AcceptInvitationCommand, CreateInvitationCommand, MembershipStore,
};
use terminalq_store::memory_lifecycle::MemoryLifecycleStore;
use terminalq_store::preferences::PreferenceStore;
use terminalq_store::room_lifecycle::{CreateRoomCommand, RoomLifecycleStore, RoomProfile};
use terminalq_store::service_bindings::{
    ConnectServiceBindingRequest, RevokeServiceBindingRequest, ServiceBindingStore,
    ServiceConnectionStatus, ServiceProviderKind, VaultStatus,
};
use terminalq_store::tx::{AtomicMutationStore, CreateResourceMutation, NewEvent};
use terminalq_store::user_room_state::{
    AddressingSelectionRecord, GetDraftQuery, ReadingPositionPatch, UpdateReadStateCommand,
    UpsertDraftCommand, UserRoomStateStore,
};
use terminalq_store::{INITIAL_REVOCATION_EPOCH, SQLITE_BUSY_TIMEOUT, startup};

static NEXT_DIR: AtomicU64 = AtomicU64::new(1);

struct TestDir {
    path: PathBuf,
}

impl TestDir {
    fn new(label: &str) -> Self {
        let seq = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "terminalq-t803-{label}-{}-{seq}",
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

fn pid(value: &str) -> PrincipalId {
    PrincipalId::parse(value).expect("valid principal id")
}

fn idem(value: &str) -> IdempotencyKey {
    IdempotencyKey::parse(value).expect("valid idempotency key")
}

fn resolve_owner(id: &str, name: &str) -> ResolvedCaller {
    let principal = Principal::new(pid(id), PrincipalKind::Human, name).expect("human principal");
    let identity =
        CallerIdentity::authenticated_human(principal, format!("sess_{id}"), PrincipalRole::Owner)
            .expect("human caller identity");
    let policy = PolicyService::new(PolicyMode::Live);
    let (resolved, _) = policy
        .resolve_caller(CallerResolutionInput {
            authenticated_session: Some(identity),
            client_supplied_principal_ids: &[],
            surface: ProtectedSurface::Rest,
            operation: OperationKind::Write,
            policy_revision: Revision::new(1).expect("revision 1"),
            timestamp_epoch_ms: 1_768_480_000_000,
        })
        .expect("resolve human owner");
    resolved
}

async fn query_busy_timeout(pool: &SqlitePool) -> i64 {
    sqlx::query_scalar("PRAGMA busy_timeout")
        .fetch_one(pool)
        .await
        .expect("query PRAGMA busy_timeout")
}

async fn seed_humans_and_room(pool: &SqlitePool, owner_id: &str, member_ids: &[&str]) -> RoomId {
    sqlx::query(
        "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at)
         VALUES (?, 'human', 'Desk Owner', '2026-01-10T09:00:00Z')",
    )
    .bind(owner_id)
    .execute(pool)
    .await
    .expect("seed owner principal");

    for (idx, member_id) in member_ids.iter().enumerate() {
        sqlx::query(
            "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at)
             VALUES (?, 'human', ?, '2026-01-10T09:00:00Z')",
        )
        .bind(member_id)
        .bind(format!("Desk Member {idx}"))
        .execute(pool)
        .await
        .expect("seed member principal");
    }

    let lifecycle = RoomLifecycleStore::new(pool.clone());
    let created = lifecycle
        .create_room(CreateRoomCommand {
            actor_principal_id: pid(owner_id),
            title: "Concurrency Desk".to_owned(),
            purpose: Some("T803 SQLite busy_timeout concurrency test".to_owned()),
            profile: RoomProfile::General,
            room_kind: RoomKind::Persistent,
            preset_id: None,
            initial_bot_principal_ids: Vec::new(),
            reply_policy: None,
            execution_limits: None,
            ttl_hours: None,
            acknowledge_temporary_exceptions: false,
            idempotency_key: idem("t803-create-room"),
            now: "2026-01-10T09:01:00Z".to_owned(),
        })
        .await
        .expect("create room");
    let room_id = RoomId::parse(&created.room.room_id).expect("valid room id");

    let membership = MembershipStore::new(pool.clone()).with_shared_human_rooms_enabled(true);
    for (idx, member_id) in member_ids.iter().enumerate() {
        let invitation = membership
            .create_invitation(CreateInvitationCommand {
                room_id: room_id.clone(),
                actor_principal_id: pid(owner_id),
                invitee_principal_id: pid(member_id),
                invitee_kind: PrincipalKind::Human,
                room_role: RoomMembershipRole::Member,
                history_mode: HistoryBoundaryMode::FutureOnly,
                history_visible_from_seq: None,
                history_visible_through_seq: None,
                expires_in_hours: Some(24),
                confirm_bot_disclosure: Some(false),
                expected_roster_revision: None,
                idempotency_key: idem(&format!("t803-invite-{idx}")),
                now: "2026-01-10T09:02:00Z".to_owned(),
            })
            .await
            .expect("create member invitation");
        membership
            .accept_invitation(AcceptInvitationCommand {
                invitation_id: terminalq_domain::membership::InvitationId::parse(
                    &invitation.invitation_id,
                )
                .expect("invitation id"),
                actor_principal_id: pid(member_id),
                confirm_role_and_boundary: true,
                invitation_code: Some(invitation.invitation_code),
                idempotency_key: idem(&format!("t803-accept-{idx}")),
                now: "2026-01-10T09:03:00Z".to_owned(),
            })
            .await
            .expect("accept member invitation");
    }

    room_id
}

#[tokio::test]
async fn primary_sqlite_pools_configure_busy_timeout_at_least_5000ms() {
    let dir = TestDir::new("busy-timeout-pragma");
    let db_path = dir.path().join("store.sqlite3");

    let pool = startup::open_local(&db_path, true)
        .await
        .expect("open_local must initialize WAL database");
    let journal_mode: String = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(&pool)
        .await
        .expect("query journal_mode");
    assert_eq!(journal_mode.to_ascii_lowercase(), "wal");

    let expected_ms = i64::try_from(SQLITE_BUSY_TIMEOUT.as_millis()).expect("timeout ms");
    assert!(
        expected_ms >= 5_000,
        "shared SQLITE_BUSY_TIMEOUT must be at least 5000ms"
    );

    let open_local_timeout = query_busy_timeout(&pool).await;
    assert!(
        open_local_timeout >= 5_000,
        "startup::open_local pool busy_timeout must be >= 5000ms, got {open_local_timeout}"
    );

    let lazy_store = AtomicMutationStore::connect_lazy(&db_path);
    let lazy_timeout = query_busy_timeout(lazy_store.pool()).await;
    assert!(
        lazy_timeout >= 5_000,
        "AtomicMutationStore::connect_lazy busy_timeout must be >= 5000ms, got {lazy_timeout}"
    );
    lazy_store.pool().close().await;
    pool.close().await;

    let pref_path = dir.path().join("preferences.sqlite3");
    let pref_store = PreferenceStore::open(&pref_path)
        .await
        .expect("PreferenceStore::open");
    let pref_timeout = query_busy_timeout(pref_store.pool()).await;
    assert!(
        pref_timeout >= 5_000,
        "PreferenceStore::open busy_timeout must be >= 5000ms, got {pref_timeout}"
    );
    pref_store.pool().close().await;
}

#[tokio::test]
async fn concurrent_writers_wait_cleanly_within_busy_timeout_via_begin_immediate() {
    let dir = TestDir::new("concurrent-writers");
    let db_path = dir.path().join("store.sqlite3");
    let pool = startup::open_local(&db_path, false)
        .await
        .expect("open_local");

    let members = ["prn_writer_a", "prn_writer_b", "prn_writer_c"];
    let room_id = seed_humans_and_room(&pool, "prn_owner_conc", &members).await;

    // Acquire a real external SQLite write lock on an independent connection to
    // guarantee write-lock overlap across all concurrent store writers.
    let blocker_pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(&db_path)
                .foreign_keys(true)
                .journal_mode(SqliteJournalMode::Wal)
                .busy_timeout(SQLITE_BUSY_TIMEOUT),
        )
        .await
        .expect("open external blocker connection");
    let blocker_tx = blocker_pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("blocker acquires immediate write lock");

    let user_state = UserRoomStateStore::new(pool.clone());
    let binding_store = ServiceBindingStore::new(pool.clone(), PolicyMode::Live);
    let lazy_atomic = AtomicMutationStore::connect_lazy(&db_path);

    let mut handles = Vec::new();

    // Writer 1-3: UserRoomStateStore::upsert_draft + update_read_state (exercises
    // direct BEGIN IMMEDIATE helper in user_room_state.rs under lock contention).
    for (idx, member_id) in members.iter().enumerate() {
        let store = user_state.clone();
        let rid = room_id.clone();
        let actor = pid(member_id);
        handles.push(tokio::spawn(async move {
            store
                .upsert_draft(UpsertDraftCommand {
                    room_id: rid.clone(),
                    actor_principal_id: actor.clone(),
                    body: format!("Concurrent draft {idx}"),
                    parent_contribution_id: None,
                    addressing: AddressingSelectionRecord {
                        mode: AddressingMode::DefaultPolicy.as_str().to_owned(),
                        selected_principal_ids: Vec::new(),
                        mention_handles: Vec::new(),
                        broadcast_confirmed: false,
                        desk_convened: false,
                        humans_only: false,
                    },
                    starter_id: None,
                    now: "2026-01-10T09:05:00Z".to_owned(),
                })
                .await
                .map_err(|err| format!("upsert_draft({idx}) failed: {err:?}"))?;

            store
                .update_read_state(UpdateReadStateCommand {
                    room_id: rid,
                    actor_principal_id: actor,
                    last_read_seq: 0,
                    reading_position: ReadingPositionPatch::Unchanged,
                    mark_all_read: true,
                    expected_revision: Some(0),
                    now: "2026-01-10T09:05:01Z".to_owned(),
                })
                .await
                .map_err(|err| format!("update_read_state({idx}) failed: {err:?}"))?;
            Ok::<_, String>(())
        }));
    }

    // Writer 4: AtomicMutationStore::connect_lazy write transaction (exercises
    // tx.rs::lazy_pool busy_timeout + BEGIN IMMEDIATE).
    {
        let atomic = lazy_atomic.clone();
        let rid = room_id.clone();
        handles.push(tokio::spawn(async move {
            let mutation = CreateResourceMutation {
                actor_principal_id: pid("prn_owner_conc"),
                operation: "room_submission_create".to_owned(),
                idempotency_key: idem("t803-lazy-create-01"),
                request_fingerprint: RequestFingerprint::from_bytes(b"t803-lazy-create-01"),
                room_id: rid,
                resource_id: ResourceId::parse("res_t803_lazy_01").expect("resource id"),
                expected_room_revision: None,
                unmatchable_expected_room_revision: None,
                final_room_revision_json_pointer: None,
                state_json: serde_json::json!({ "status": "ok" }).to_string(),
                occurred_at: "2026-01-10T09:05:02Z".to_owned(),
                events: vec![
                    NewEvent::new(
                        EventId::parse("evt_t803_lazy.0001").expect("event id"),
                        "submission.filing",
                        serde_json::json!({
                            "submission_id": "res_t803_lazy_01",
                            "step_id": "step_filing",
                            "label": "File submission",
                            "status": "active",
                        })
                        .to_string(),
                        "2026-01-10T09:05:02Z",
                    )
                    .expect("valid event"),
                ],
            };
            atomic
                .create_resource(mutation)
                .await
                .map_err(|err| format!("lazy create_resource failed: {err:?}"))?;
            Ok::<_, String>(())
        }));
    }

    // Writer 5: ServiceBindingStore::connect on open_local pool.
    {
        let store = binding_store.clone();
        handles.push(tokio::spawn(async move {
            let caller = resolve_owner("prn_owner_conc", "Desk Owner");
            store
                .connect(
                    &caller,
                    ConnectServiceBindingRequest {
                        binding_id: "bnd_t803_conc_01".to_owned(),
                        provider: ServiceProviderKind::Watchlist,
                        account_ref: "acct-conc-01".to_owned(),
                        account_label: "Concurrency Watchlist".to_owned(),
                        granted_scopes: vec!["watchlist:read".to_owned()],
                        vault_ref: "vlt_t803_conc_01".to_owned(),
                        vault_status: VaultStatus::Available,
                        processing_policy: None,
                        expires_at: None,
                        now: "2026-01-10T09:05:03Z".to_owned(),
                        timestamp_epoch_ms: 1_768_480_303_000,
                    },
                )
                .await
                .map_err(|err| format!("service binding connect failed: {err:?}"))?;
            Ok::<_, String>(())
        }));
    }

    // Hold the write lock long enough that 0ms busy_timeout would fail immediately,
    // then release it cleanly well within the 5000ms busy_timeout.
    tokio::time::sleep(Duration::from_millis(200)).await;
    blocker_tx
        .commit()
        .await
        .expect("release external write lock");

    for handle in handles {
        let outcome = handle.await.expect("writer task must not panic");
        assert!(
            outcome.is_ok(),
            "concurrent writer must wait within busy_timeout without SQLITE_BUSY: {outcome:?}"
        );
    }

    // Confirm every concurrent write persisted cleanly.
    for (idx, member_id) in members.iter().enumerate() {
        let draft = user_state
            .get_draft(GetDraftQuery {
                room_id: room_id.clone(),
                actor_principal_id: pid(member_id),
                now: "2026-01-10T09:06:00Z".to_owned(),
            })
            .await
            .expect("read persisted draft")
            .draft
            .expect("draft must exist");
        assert_eq!(draft.body, format!("Concurrent draft {idx}"));
    }

    let binding_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM service_bindings WHERE binding_id = ?")
            .bind("bnd_t803_conc_01")
            .fetch_one(&pool)
            .await
            .expect("count connected binding");
    assert_eq!(binding_count, 1);

    let resource_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM resources WHERE id = 'res_t803_lazy_01'")
            .fetch_one(&pool)
            .await
            .expect("count lazy created resource");
    assert_eq!(resource_count, 1);

    lazy_atomic.pool().close().await;
    blocker_pool.close().await;
    pool.close().await;
}

#[tokio::test]
async fn parallel_begin_immediate_writers_across_open_local_pools_succeed_without_lock_errors() {
    let dir = TestDir::new("parallel-begin-immediate");
    let db_path = dir.path().join("store.sqlite3");
    let pool_a = startup::open_local(&db_path, false)
        .await
        .expect("open_local pool A");
    let members = [
        "prn_par_0",
        "prn_par_1",
        "prn_par_2",
        "prn_par_3",
        "prn_par_4",
        "prn_par_5",
    ];
    let room_id = seed_humans_and_room(&pool_a, "prn_owner_par", &members).await;
    let pool_b = startup::open_local(&db_path, false)
        .await
        .expect("open_local pool B");

    let mut handles = Vec::new();
    for (idx, member_id) in members.iter().enumerate() {
        let pool = if idx % 2 == 0 {
            pool_a.clone()
        } else {
            pool_b.clone()
        };
        let store = UserRoomStateStore::new(pool);
        let rid = room_id.clone();
        let actor = pid(member_id);
        handles.push(tokio::spawn(async move {
            for round in 0..4_u32 {
                store
                    .upsert_draft(UpsertDraftCommand {
                        room_id: rid.clone(),
                        actor_principal_id: actor.clone(),
                        body: format!("worker-{idx}-round-{round}"),
                        parent_contribution_id: None,
                        addressing: AddressingSelectionRecord {
                            mode: AddressingMode::DefaultPolicy.as_str().to_owned(),
                            selected_principal_ids: Vec::new(),
                            mention_handles: Vec::new(),
                            broadcast_confirmed: false,
                            desk_convened: false,
                            humans_only: false,
                        },
                        starter_id: None,
                        now: format!("2026-01-10T09:10:0{round}Z"),
                    })
                    .await
                    .map_err(|err| format!("worker {idx} round {round} failed: {err:?}"))?;
            }
            Ok::<_, String>(())
        }));
    }

    for handle in handles {
        let outcome = handle.await.expect("parallel task must not panic");
        assert!(
            outcome.is_ok(),
            "parallel BEGIN IMMEDIATE writers must not fail with database is locked: {outcome:?}"
        );
    }

    let verifier = UserRoomStateStore::new(pool_a.clone());
    for (idx, member_id) in members.iter().enumerate() {
        let draft = verifier
            .get_draft(GetDraftQuery {
                room_id: room_id.clone(),
                actor_principal_id: pid(member_id),
                now: "2026-01-10T09:11:00Z".to_owned(),
            })
            .await
            .expect("verify final draft")
            .draft
            .expect("final draft exists");
        assert_eq!(draft.body, format!("worker-{idx}-round-3"));
    }

    pool_b.close().await;
    pool_a.close().await;
}

#[tokio::test]
async fn service_binding_insert_and_revoke_use_consistent_initial_revocation_epoch() {
    let dir = TestDir::new("revocation-epoch");
    let db_path = dir.path().join("store.sqlite3");
    let pool = startup::open_local(&db_path, false)
        .await
        .expect("open_local");

    let owner_id = pid("prn_epoch_owner");
    sqlx::query(
        "INSERT INTO principals (id, kind, display_name, created_at)
         VALUES (?, 'human', 'Epoch Owner', '2026-01-10T09:00:00Z')",
    )
    .bind(owner_id.as_str())
    .execute(&pool)
    .await
    .expect("seed owner principal");

    let lifecycle = MemoryLifecycleStore::from_pool(pool.clone(), PolicyMode::Live);
    let bindings = ServiceBindingStore::new(pool.clone(), PolicyMode::Live);
    let caller = resolve_owner(owner_id.as_str(), "Epoch Owner");

    // 1. Fresh owner without a `privacy_policy_epochs` row must return the exact
    // same initial revocation epoch (`1`) across all store readers (no `0 -> 1` drift).
    let row_exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM privacy_policy_epochs WHERE owner_principal_id = ?)",
    )
    .bind(owner_id.as_str())
    .fetch_one(&pool)
    .await
    .expect("check policy epochs table");
    assert!(!row_exists, "fresh owner should start without an epoch row");

    assert_eq!(INITIAL_REVOCATION_EPOCH, 1);
    assert_eq!(
        lifecycle
            .current_owner_revocation_epoch(&owner_id)
            .await
            .expect("lifecycle absent-row revocation_epoch"),
        INITIAL_REVOCATION_EPOCH
    );
    assert_eq!(
        bindings
            .current_owner_revocation_epoch(&owner_id)
            .await
            .expect("service_bindings absent-row revocation_epoch"),
        INITIAL_REVOCATION_EPOCH
    );

    // 2. Inserting a new service binding persists the same initial revocation_epoch (`1`)
    // without causing a spurious `0 -> 1` epoch jump.
    let first = bindings
        .connect(
            &caller,
            ConnectServiceBindingRequest {
                binding_id: "bnd_epoch_01".to_owned(),
                provider: ServiceProviderKind::Portfolio,
                account_ref: "acct-epoch-01".to_owned(),
                account_label: "Epoch Portfolio".to_owned(),
                granted_scopes: vec!["portfolio:positions:read".to_owned()],
                vault_ref: "vlt_epoch_01".to_owned(),
                vault_status: VaultStatus::Available,
                processing_policy: None,
                expires_at: None,
                now: "2026-01-10T09:05:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_480_300_000,
            },
        )
        .await
        .expect("connect first service binding");

    let stored_binding_epoch: i64 =
        sqlx::query_scalar("SELECT revocation_epoch FROM service_bindings WHERE binding_id = ?")
            .bind(&first.binding_id)
            .fetch_one(&pool)
            .await
            .expect("load inserted binding revocation_epoch");
    let stored_owner_epoch: i64 = sqlx::query_scalar(
        "SELECT revocation_epoch FROM privacy_policy_epochs WHERE owner_principal_id = ?",
    )
    .bind(owner_id.as_str())
    .fetch_one(&pool)
    .await
    .expect("load owner revocation_epoch");

    assert_eq!(
        stored_binding_epoch,
        i64::try_from(INITIAL_REVOCATION_EPOCH).unwrap()
    );
    assert_eq!(
        stored_owner_epoch,
        i64::try_from(INITIAL_REVOCATION_EPOCH).unwrap()
    );
    assert_eq!(
        lifecycle
            .current_owner_revocation_epoch(&owner_id)
            .await
            .expect("lifecycle epoch after insert"),
        INITIAL_REVOCATION_EPOCH
    );
    assert_eq!(
        bindings
            .current_owner_revocation_epoch(&owner_id)
            .await
            .expect("service_bindings epoch after insert"),
        INITIAL_REVOCATION_EPOCH
    );

    // 3. Revoking the service binding advances revocation_epoch monotonically from 1 -> 2
    // across the receipt, service_bindings row, privacy_policy_epochs, and all readers.
    let revoked = bindings
        .revoke(
            &caller,
            &first.binding_id,
            RevokeServiceBindingRequest {
                expected_revision: Revision::new(first.revision).expect("valid revision"),
                reason: Some("owner disconnect".to_owned()),
                now: "2026-01-10T09:06:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_480_360_000,
            },
        )
        .await
        .expect("revoke first binding");
    assert_eq!(revoked.binding.status, ServiceConnectionStatus::Revoked);
    assert_eq!(revoked.revocation_epoch, INITIAL_REVOCATION_EPOCH + 1);

    let revoked_binding_epoch: i64 =
        sqlx::query_scalar("SELECT revocation_epoch FROM service_bindings WHERE binding_id = ?")
            .bind(&first.binding_id)
            .fetch_one(&pool)
            .await
            .expect("load revoked binding revocation_epoch");
    assert_eq!(revoked_binding_epoch, 2);
    assert_eq!(
        lifecycle
            .current_owner_revocation_epoch(&owner_id)
            .await
            .expect("lifecycle epoch after revoke"),
        2
    );
    assert_eq!(
        bindings
            .current_owner_revocation_epoch(&owner_id)
            .await
            .expect("service_bindings epoch after revoke"),
        2
    );

    // 4. Subsequent binding insert inherits the owner's current epoch (`2`) and
    // its revocation advances monotonically to `3`.
    let second = bindings
        .connect(
            &caller,
            ConnectServiceBindingRequest {
                binding_id: "bnd_epoch_02".to_owned(),
                provider: ServiceProviderKind::Watchlist,
                account_ref: "acct-epoch-02".to_owned(),
                account_label: "Epoch Watchlist".to_owned(),
                granted_scopes: vec!["watchlist:read".to_owned()],
                vault_ref: "vlt_epoch_02".to_owned(),
                vault_status: VaultStatus::Available,
                processing_policy: None,
                expires_at: None,
                now: "2026-01-10T09:07:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_480_420_000,
            },
        )
        .await
        .expect("connect second service binding");
    let second_binding_epoch: i64 =
        sqlx::query_scalar("SELECT revocation_epoch FROM service_bindings WHERE binding_id = ?")
            .bind(&second.binding_id)
            .fetch_one(&pool)
            .await
            .expect("load second binding revocation_epoch");
    assert_eq!(second_binding_epoch, 2);

    let second_revoked = bindings
        .revoke(
            &caller,
            &second.binding_id,
            RevokeServiceBindingRequest {
                expected_revision: Revision::new(second.revision).expect("valid revision"),
                reason: Some("second disconnect".to_owned()),
                now: "2026-01-10T09:08:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_480_480_000,
            },
        )
        .await
        .expect("revoke second binding");
    assert_eq!(second_revoked.revocation_epoch, 3);
    assert_eq!(
        lifecycle
            .current_owner_revocation_epoch(&owner_id)
            .await
            .expect("lifecycle epoch after second revoke"),
        3
    );
    assert_eq!(
        bindings
            .current_owner_revocation_epoch(&owner_id)
            .await
            .expect("service_bindings epoch after second revoke"),
        3
    );

    pool.close().await;
}
