//! Integration tests for `terminalq-08-spine-security-contracts:T802`:
//! - `TQ-109`: `EventStore::decode_event` decodes all 5 `PRIVACY_DURABLE_EVENT_TYPES`
//!   and all 12 `ROOM_DURABLE_EVENT_TYPES` without `CorruptData` or false `SequenceGap`.
//! - `TQ-110`: `RunRecoveryStore::decode_replayed_event` delegates to the shared
//!   decoder and replays all room and privacy events with `executions_initiated == 0`.
//! - `TQ-111`: Deletion and backup redaction preserve strict
//!   `#[serde(deny_unknown_fields)]` compliance, closed-schema tombstones,
//!   backward-compatibility for already-persisted legacy rows, and fail-closed
//!   rejection of malformed or extra-field payloads.

#![forbid(unsafe_code)]

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::SqlitePool;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::ids::{EventId, IdempotencyKey, Revision};
use terminalq_domain::memory::{MemoryCaptureMethod, MemoryScope};
use terminalq_domain::policy::{
    CallerIdentity, CallerResolutionInput, OperationKind, PolicyMode, PolicyService, PrincipalRole,
    ProtectedSurface, ResolvedCaller,
};
use terminalq_domain::room::RoomId;
use terminalq_domain::room_policy::RoomKind;
use terminalq_store::deletion_journal::{
    DEFAULT_BACKUP_RETENTION_DAYS, DeletionCoordinator, PrivacyJournal, PurgeWorker,
    compute_resource_digest, default_journal_path_for_store,
};
use terminalq_store::disclosures::{DisclosureStore, PRIVACY_DURABLE_EVENT_TYPES};
use terminalq_store::dispatch::EventDispatcher;
use terminalq_store::encrypted_backup::{
    BackupMasterKey, CreateEncryptedBackupRequest, RestoreEncryptedBackupRequest,
    create_encrypted_backup, restore_encrypted_backup,
};
use terminalq_store::events::{
    DurableEvent, EventStore, EventStoreError, REDACTED_DELETED_PLACEHOLDER,
    ROOM_DURABLE_EVENT_TYPES, RedactedDeletionTombstone, ReplayCursor, ReplayDecision,
    ReplayLimits, ReplayPageDecision, ReplayReset, is_declared_durable_event_type,
};
use terminalq_store::memory_store::{CreateMemoryRequest, ForgetMemoryRequest, MemoryStore};
use terminalq_store::room_lifecycle::{CreateRoomCommand, RoomLifecycleStore, RoomProfile};
use terminalq_store::run_recovery::{RunRecoveryError, RunRecoveryStore};
use terminalq_store::service_bindings::{
    ServiceConnectionStatus, ServiceProviderKind, VaultStatus,
};
use terminalq_store::startup::open_local;
use terminalq_store::tx::{CommittedEventPublisher, DispatchPublishResult, NewEvent};

const OWNER_ID: &str = "usr_t802_owner_01";
const MEMBER_ID: &str = "usr_t802_member_01";
const BOT_ID: &str = "bot_t802_analyst_01";
const T0: &str = "2026-04-01T10:00:00Z";
const T_PLUS_5M: &str = "2026-04-01T10:05:00Z";
const T_PLUS_10M: &str = "2026-04-01T10:10:00Z";
const T_PLUS_25H: &str = "2026-04-02T11:00:00Z";
const T_PLUS_25H_10M: &str = "2026-04-02T11:10:00Z";
const T0_MS: u64 = 1_775_037_600_000;

struct TestEnv {
    dir: PathBuf,
    store_path: PathBuf,
    journal_path: PathBuf,
    pool: SqlitePool,
    journal: PrivacyJournal,
    memory_store: MemoryStore,
    coordinator: DeletionCoordinator,
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn unique_test_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock after epoch")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("tq-t802-{tag}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp test dir");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
            .expect("set private dir permissions");
    }
    dir
}

fn resolved_human(id: &str, name: &str, role: PrincipalRole) -> ResolvedCaller {
    let policy = PolicyService::new(PolicyMode::Synthetic);
    let principal =
        Principal::new(PrincipalId::parse(id).unwrap(), PrincipalKind::Human, name).unwrap();
    let identity =
        CallerIdentity::authenticated_human(principal, format!("sess_{id}"), role).unwrap();
    policy
        .resolve_caller(CallerResolutionInput {
            authenticated_session: Some(identity),
            client_supplied_principal_ids: &[],
            surface: ProtectedSurface::Memory,
            operation: OperationKind::Delete,
            policy_revision: Revision::new(1).unwrap(),
            timestamp_epoch_ms: T0_MS,
        })
        .unwrap()
        .0
}

fn ts(raw: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(raw)
        .expect("valid rfc3339")
        .with_timezone(&Utc)
}

async fn setup_env(tag: &str) -> TestEnv {
    let dir = unique_test_dir(tag);
    let store_path = dir.join("store.sqlite3");
    let pool = open_local(&store_path, true).await.expect("open store");
    let journal_path = default_journal_path_for_store(&store_path);
    let journal = PrivacyJournal::open(&journal_path)
        .await
        .expect("open privacy journal");

    for (pid, kind, display_name) in [
        (OWNER_ID, "human", "T802 Owner"),
        (MEMBER_ID, "human", "T802 Member"),
        (BOT_ID, "bot", "T802 Analyst"),
    ] {
        sqlx::query(
            "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at)
             VALUES (?, ?, ?, ?)",
        )
        .bind(pid)
        .bind(kind)
        .bind(display_name)
        .bind(T0)
        .execute(&pool)
        .await
        .expect("seed principal");
    }

    let memory_store = MemoryStore::new(pool.clone(), PolicyMode::Synthetic);
    let coordinator =
        DeletionCoordinator::new(pool.clone(), journal.clone(), PolicyMode::Synthetic);

    TestEnv {
        dir,
        store_path,
        journal_path,
        pool,
        journal,
        memory_store,
        coordinator,
    }
}

async fn seed_raw_room(pool: &SqlitePool, room_id: &str) {
    sqlx::query(
        "INSERT INTO rooms (id, owner_principal_id, title, created_at)
         VALUES (?, ?, 'T802 Replay Room', ?)",
    )
    .bind(room_id)
    .bind(OWNER_ID)
    .bind(T0)
    .execute(pool)
    .await
    .expect("insert room");

    sqlx::query(
        "INSERT OR IGNORE INTO room_members (room_id, principal_id, role)
         VALUES (?, ?, 'owner')",
    )
    .bind(room_id)
    .bind(OWNER_ID)
    .execute(pool)
    .await
    .expect("insert room owner member");

    sqlx::query(
        "INSERT OR IGNORE INTO resources (id, owner_principal_id, room_id, created_at)
         VALUES (?, NULL, ?, ?)",
    )
    .bind(room_id)
    .bind(room_id)
    .bind(T0)
    .execute(pool)
    .await
    .expect("insert room resource");
}

#[allow(clippy::too_many_arguments)]
async fn append_raw_event(
    pool: &SqlitePool,
    room_id: &str,
    seq: i64,
    event_id: &str,
    event_type: &str,
    entity_id: &str,
    entity_revision: i64,
    cause_kind: &str,
    actor_principal_id: Option<&str>,
    occurred_at: &str,
    payload_json: &str,
) {
    sqlx::query(
        "INSERT OR IGNORE INTO resources (id, owner_principal_id, room_id, created_at)
         VALUES (?, NULL, ?, ?)",
    )
    .bind(entity_id)
    .bind(room_id)
    .bind(occurred_at)
    .execute(pool)
    .await
    .expect("seed event resource");

    sqlx::query(
        "INSERT INTO room_mutation_heads (room_id, revision, last_event_sequence)
         VALUES (?, ?, ?)
         ON CONFLICT(room_id) DO UPDATE SET
             revision = MAX(room_mutation_heads.revision, excluded.revision),
             last_event_sequence = MAX(room_mutation_heads.last_event_sequence, excluded.last_event_sequence)",
    )
    .bind(room_id)
    .bind(seq)
    .bind(seq)
    .execute(pool)
    .await
    .expect("upsert room head");

    sqlx::query(
        "INSERT INTO durable_event_retention_floors (room_id, first_retained_sequence)
         VALUES (?, 1)
         ON CONFLICT(room_id) DO NOTHING",
    )
    .bind(room_id)
    .execute(pool)
    .await
    .expect("ensure retention floor");

    sqlx::query(
        "INSERT INTO durable_events (
             event_id, room_id, room_sequence, event_type, entity_id, entity_revision,
             cause_kind, actor_principal_id, occurred_at, payload_json
         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(event_id)
    .bind(room_id)
    .bind(seq)
    .bind(event_type)
    .bind(entity_id)
    .bind(entity_revision)
    .bind(cause_kind)
    .bind(actor_principal_id)
    .bind(occurred_at)
    .bind(payload_json)
    .execute(pool)
    .await
    .expect("insert durable event");
}

#[derive(Debug, Default)]
struct RecordingPublisher {
    published: Mutex<Vec<DurableEvent>>,
    resets: Mutex<Vec<(RoomId, ReplayReset)>>,
}

impl RecordingPublisher {
    fn published_events(&self) -> Vec<DurableEvent> {
        self.published.lock().expect("lock published").clone()
    }

    fn resets(&self) -> Vec<(RoomId, ReplayReset)> {
        self.resets.lock().expect("lock resets").clone()
    }
}

impl CommittedEventPublisher for RecordingPublisher {
    fn publish_committed(&self, event: DurableEvent) -> DispatchPublishResult {
        self.published.lock().expect("lock published").push(event);
        DispatchPublishResult::Accepted
    }

    fn reset_room(&self, room_id: &RoomId, reason: ReplayReset) -> DispatchPublishResult {
        self.resets
            .lock()
            .expect("lock resets")
            .push((room_id.clone(), reason));
        DispatchPublishResult::Accepted
    }
}

fn replay_limits() -> ReplayLimits {
    ReplayLimits {
        event_cap: 64,
        byte_cap: 256 * 1024,
    }
}

async fn assert_retention_floor_matches(pool: &SqlitePool, room_id: &str) {
    let violations: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)
         FROM room_mutation_heads AS heads
         LEFT JOIN durable_event_retention_floors AS floors
           ON floors.room_id = heads.room_id
         LEFT JOIN (
             SELECT room_id, MIN(room_sequence) AS min_sequence
             FROM durable_events
             GROUP BY room_id
         ) AS events ON events.room_id = heads.room_id
         WHERE heads.room_id = ?
           AND (
               floors.room_id IS NULL
               OR floors.first_retained_sequence > heads.last_event_sequence + 1
               OR floors.first_retained_sequence
                  <> COALESCE(events.min_sequence, heads.last_event_sequence + 1)
           )",
    )
    .bind(room_id)
    .fetch_one(pool)
    .await
    .expect("query retention floor invariant");
    assert_eq!(
        violations, 0,
        "durable_event_retention_floors must remain consistent for {room_id}"
    );
}

// ============================================================================
// Test 1: All 12 room + all 5 privacy durable events decode, dispatch & replay
// ============================================================================

#[tokio::test]
async fn all_room_and_privacy_durable_events_replay_and_dispatch_without_drops_or_sequence_gaps() {
    let env = setup_env("all-room-privacy-events").await;
    let room_id_str = "room_t802_all_01";
    let room_id = RoomId::parse(room_id_str).expect("valid room id");
    let owner_pid = PrincipalId::parse(OWNER_ID).expect("valid owner id");

    // Verify the centralized registry covers all 12 room + 5 privacy event types.
    for event_type in ROOM_DURABLE_EVENT_TYPES {
        assert!(
            is_declared_durable_event_type(event_type),
            "room event {event_type} must be declared"
        );
    }
    for event_type in PRIVACY_DURABLE_EVENT_TYPES {
        assert!(
            is_declared_durable_event_type(event_type),
            "privacy event {event_type} must be declared"
        );
    }

    seed_raw_room(&env.pool, room_id_str).await;

    let digest_hex = compute_resource_digest("mem_t802_digest_01");
    let content_sha = compute_resource_digest("Approved private disclosure summary");

    // Seed every single ROOM_DURABLE_EVENT_TYPES (12), every PRIVACY_DURABLE_EVENT_TYPES (5),
    // plus one runtime event (`botrun.status`) and one core event (`contribution.created`).
    let seeded: Vec<(&str, &str, i64, &str, Value)> = vec![
        // 12 ROOM_DURABLE_EVENT_TYPES
        (
            "room.updated",
            room_id_str,
            1,
            "mutation",
            json!({
                "room_id": room_id_str,
                "revision": 1,
                "room_kind": "persistent",
                "room_status": "active",
                "policy_revision": 1,
                "roster_revision": 1,
                "title": "T802 Replay Room",
                "purpose": "Verify complete event replay",
                "expires_at": null
            }),
        ),
        (
            "room.archived",
            room_id_str,
            2,
            "mutation",
            json!({
                "room_id": room_id_str,
                "revision": 2,
                "archived_at": T0,
                "cancelled_run_count": 0,
                "revoked_invitation_count": 0
            }),
        ),
        (
            "room.expired",
            room_id_str,
            3,
            "system",
            json!({
                "room_id": room_id_str,
                "revision": 3,
                "expired_at": T0,
                "purged_at": null,
                "policy_reason": "temporary_room_ttl_expired"
            }),
        ),
        (
            "member.joined",
            room_id_str,
            2,
            "mutation",
            json!({
                "principal_id": MEMBER_ID,
                "kind": "human",
                "display_name": "T802 Member",
                "room_role": "member",
                "history_visible_from_seq": 4,
                "roster_revision": 2,
                "invitation_id": "inv_t802_01"
            }),
        ),
        (
            "member.removed",
            room_id_str,
            3,
            "mutation",
            json!({
                "principal_id": MEMBER_ID,
                "kind": "human",
                "roster_revision": 3,
                "cancelled_run_count": 0,
                "authorship_retained": true
            }),
        ),
        (
            "invitation.updated",
            "inv_t802_01",
            1,
            "mutation",
            json!({
                "invitation_id": "inv_t802_01",
                "invitee_principal_id": MEMBER_ID,
                "invitee_kind": "human",
                "room_role": "member",
                "status": "accepted",
                "revision": 1,
                "expires_at": T_PLUS_25H
            }),
        ),
        (
            "message.created",
            "ctb_t802_msg_01",
            1,
            "submission",
            json!({
                "contribution_id": "ctb_t802_msg_01",
                "order": 1,
                "author_principal_id": OWNER_ID,
                "author_kind": "human",
                "contribution_kind": "message",
                "revision": 1,
                "root_contribution_id": null,
                "parent_contribution_id": null,
                "turn_id": "trn_t802_01",
                "addressed_principal_ids": [BOT_ID]
            }),
        ),
        (
            "turn.updated",
            "trn_t802_01",
            1,
            "system",
            json!({
                "turn_id": "trn_t802_01",
                "trigger_contribution_id": "ctb_t802_msg_01",
                "status": "running",
                "revision": 1,
                "input_cutoff_seq": 7,
                "missing_count": 0,
                "coordinator_synthesis_contribution_id": null,
                "default_collapsed": true,
                "wall_time_ms": 120
            }),
        ),
        (
            "bot.run.updated",
            "run_t802_room_01",
            1,
            "system",
            json!({
                "run_id": "run_t802_room_01",
                "turn_id": "trn_t802_01",
                "bot_principal_id": BOT_ID,
                "status": "completed",
                "revision": 1,
                "execution_generation": 1,
                "queue_position": null,
                "contribution_id": "ctb_t802_msg_01",
                "failure_reason": null
            }),
        ),
        (
            "handoff.created",
            "hof_t802_01",
            1,
            "system",
            json!({
                "handoff_id": "hof_t802_01",
                "turn_id": "trn_t802_01",
                "requester_principal_id": BOT_ID,
                "target_principal_id": BOT_ID,
                "parent_run_id": "run_t802_room_01",
                "originating_message_id": "ctb_t802_msg_01",
                "hop_depth": 1,
                "status": "accepted",
                "child_run_id": null,
                "result_contribution_id": null
            }),
        ),
        (
            "pin.updated",
            "pin_t802_01",
            1,
            "mutation",
            json!({
                "pin_id": "pin_t802_01",
                "scope": "room",
                "target_kind": "contribution",
                "target_id": "ctb_t802_msg_01",
                "action": "pinned",
                "revision": 1
            }),
        ),
        (
            "read.state.updated",
            room_id_str,
            1,
            "mutation",
            json!({
                "principal_id": OWNER_ID,
                "last_read_seq": 7,
                "unread_replies": 0,
                "unread_mentions": 0,
                "unread_approvals": 0,
                "revision": 1,
                "reading_position_contribution_id": "ctb_t802_msg_01"
            }),
        ),
        // 5 PRIVACY_DURABLE_EVENT_TYPES
        (
            "service.revoked",
            "bnd_t802_01",
            2,
            "mutation",
            json!({
                "binding_id": "bnd_t802_01",
                "owner_principal_id": OWNER_ID,
                "provider": "portfolio",
                "vault_status": "revoked",
                "status": "revoked",
                "revocation_epoch": 2,
                "policy_version": 2,
                "revision": 2,
                "invalidated_disclosure_count": 1,
                "revoked_at": T0
            }),
        ),
        (
            "disclosure.requested",
            "dsc_t802_01",
            1,
            "mutation",
            json!({
                "disclosure_id": "dsc_t802_01",
                "owner_principal_id": OWNER_ID,
                "requester_bot_id": BOT_ID,
                "source_run_id": "run_t802_rt_01",
                "destination_room_id": room_id_str,
                "audience_scope": "room_members",
                "content_sha256": content_sha,
                "policy_version": 2,
                "status": "pending",
                "revision": 1,
                "expires_at": T_PLUS_25H
            }),
        ),
        (
            "disclosure.resolved",
            "dsc_t802_01",
            2,
            "mutation",
            json!({
                "disclosure_id": "dsc_t802_01",
                "owner_principal_id": OWNER_ID,
                "destination_room_id": room_id_str,
                "status": "approved",
                "decision": "approve_once",
                "published_contribution_id": "ctb_t802_msg_01",
                "invalidation_reason": null,
                "policy_version": 2,
                "revision": 2,
                "resolved_at": T_PLUS_5M
            }),
        ),
        (
            "memory.updated",
            "mem_t802_01",
            1,
            "mutation",
            json!({
                "memory_id": "mem_t802_01",
                "owner_principal_id": OWNER_ID,
                "scope": "user_private",
                "visibility": "owner_private",
                "confirmation_status": "confirmed",
                "status": "active",
                "version": 1,
                "revision": 1,
                "policy_version": 1,
                "excluded_from_recall": false,
                "supersedes_memory_id": null,
                "superseded_by_memory_id": null
            }),
        ),
        (
            "deletion.progressed",
            "del_t802_01",
            1,
            "system",
            json!({
                "deletion_id": "del_t802_01",
                "owner_principal_id": OWNER_ID,
                "target_kind": "saved_memory",
                "target_id_digest": digest_hex,
                "status": "completed",
                "completed_surface_count": 7,
                "total_surface_count": 7,
                "revision": 1,
                "updated_at": T_PLUS_10M,
                "completed_at": T_PLUS_10M
            }),
        ),
        // Runtime + core events mixed in the same stream
        (
            "botrun.status",
            "run_t802_rt_01",
            1,
            "system",
            json!({
                "run_id": "run_t802_rt_01",
                "turn_id": "trn_t802_01",
                "bot_id": BOT_ID,
                "bot_version": 1,
                "status": "completed",
                "revision": 1,
                "execution_generation": 1,
                "execution_mode": "synthetic",
                "has_uncertain_external_effect": false,
                "contribution_id": "ctb_t802_msg_01",
                "failure_code": null
            }),
        ),
        (
            "contribution.created",
            "ctb_t802_core_01",
            1,
            "submission",
            json!({
                "contribution_id": "ctb_t802_core_01",
                "order": 2,
                "author": {
                    "principal_id": OWNER_ID,
                    "kind": "human",
                    "display_name": "T802 Owner"
                },
                "contribution_kind": "message",
                "title": "Core contribution",
                "summary": "Core summary",
                "status": "filed",
                "stance": null
            }),
        ),
    ];

    let total_count = seeded.len();
    assert_eq!(total_count, 19);

    for (idx, (event_type, entity_id, rev, cause_kind, payload)) in seeded.iter().enumerate() {
        let seq = (idx as i64) + 1;
        let event_id = format!("evt_t802_all_{seq:02}");
        append_raw_event(
            &env.pool,
            room_id_str,
            seq,
            &event_id,
            event_type,
            entity_id,
            *rev,
            cause_kind,
            Some(OWNER_ID),
            T0,
            &payload.to_string(),
        )
        .await;
    }

    let expected_types: Vec<&str> = seeded.iter().map(|(ty, ..)| *ty).collect();

    // 1. EventStore::committed_range decodes all 19 events cleanly.
    let event_store = EventStore::new(env.pool.clone());
    let committed = event_store
        .committed_range(&room_id, 1, total_count as i64)
        .await
        .expect("EventStore::committed_range must decode all room and privacy events");
    let committed_types: Vec<&str> = committed.iter().map(DurableEvent::event_type).collect();
    assert_eq!(committed_types, expected_types);
    // Verify entity projection for member.joined / member.removed / read.state.updated.
    assert_eq!(committed[3].entity_id().as_str(), MEMBER_ID);
    assert_eq!(committed[4].entity_id().as_str(), MEMBER_ID);
    assert_eq!(committed[11].entity_id().as_str(), OWNER_ID);

    // 2. EventStore::replay + replay_page decodes all 19 events with zero resets.
    let window = match event_store
        .replay_at(
            &owner_pid,
            &room_id,
            Some(ReplayCursor::Sequence(0)),
            replay_limits(),
            ts(T_PLUS_10M),
        )
        .await
        .expect("open replay window")
    {
        ReplayDecision::Events(window) => window,
        ReplayDecision::Reset { reason, .. } => panic!("unexpected replay reset: {reason:?}"),
    };
    assert_eq!(window.latest_sequence(), total_count as i64);
    let page = match event_store
        .replay_page_at(
            &owner_pid,
            &room_id,
            window.replay_start_after(),
            window.latest_sequence(),
            replay_limits(),
            ts(T_PLUS_10M),
        )
        .await
        .expect("read replay page")
    {
        ReplayPageDecision::Events(page) => page.into_events(),
        ReplayPageDecision::Reset { reason } => panic!("unexpected replay page reset: {reason:?}"),
    };
    let page_types: Vec<&str> = page.iter().map(DurableEvent::event_type).collect();
    assert_eq!(page_types, expected_types);

    // 3. EventDispatcher publishes all 19 events in order with ZERO SequenceGap resets.
    let publisher = Arc::new(RecordingPublisher::default());
    let dispatcher = EventDispatcher::start(
        env.pool.clone(),
        Arc::clone(&publisher) as Arc<dyn CommittedEventPublisher>,
        Duration::from_millis(20),
    );
    dispatcher.handle().wake();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if publisher.published_events().len() == total_count {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("dispatcher must publish all 19 events without dropping any");
    drop(dispatcher);

    assert!(
        publisher.resets().is_empty(),
        "EventDispatcher must emit zero SequenceGap resets, got: {:?}",
        publisher.resets()
    );
    let dispatched_types: Vec<String> = publisher
        .published_events()
        .iter()
        .map(|evt| evt.event_type().to_owned())
        .collect();
    assert_eq!(
        dispatched_types,
        expected_types
            .iter()
            .map(|s| (*s).to_owned())
            .collect::<Vec<_>>()
    );

    // 4. RunRecoveryStore::replay_room_history_readonly decodes all 19 events with zero executions.
    let recovery_store = RunRecoveryStore::new(env.pool.clone());
    let report = recovery_store
        .replay_room_history_readonly(
            &owner_pid,
            &room_id,
            Some(ReplayCursor::Sequence(0)),
            replay_limits(),
        )
        .await
        .expect("RunRecoveryStore must replay all room and privacy events cleanly");
    assert_eq!(report.executions_initiated, 0);
    assert_eq!(report.latest_sequence, total_count as i64);
    let recovery_types: Vec<&str> = report.events.iter().map(|e| e.event_type()).collect();
    assert_eq!(recovery_types, expected_types);
    assert_eq!(report.events[3].entity_id().as_str(), MEMBER_ID);
    assert_eq!(report.events[4].entity_id().as_str(), MEMBER_ID);
    assert_eq!(report.events[11].entity_id().as_str(), OWNER_ID);

    // 5. Real store-emitted lifecycle + privacy events replay cleanly through RunRecoveryStore.
    let room_lifecycle = RoomLifecycleStore::new(env.pool.clone());
    let created_room = room_lifecycle
        .create_room(CreateRoomCommand {
            actor_principal_id: owner_pid.clone(),
            title: "Live Emitted Room".to_owned(),
            purpose: Some("Verify real emitters".to_owned()),
            profile: RoomProfile::General,
            room_kind: RoomKind::Persistent,
            preset_id: None,
            initial_bot_principal_ids: vec![],
            reply_policy: None,
            execution_limits: None,
            ttl_hours: None,
            acknowledge_temporary_exceptions: false,
            idempotency_key: IdempotencyKey::parse("idem-t802-live-room").unwrap(),
            now: T0.to_owned(),
        })
        .await
        .expect("create real room");
    let live_room_id = RoomId::parse(&created_room.room.room_id).unwrap();
    let owner_caller = resolved_human(OWNER_ID, "T802 Owner", PrincipalRole::Owner);
    let _mem = env
        .memory_store
        .create_memory(
            &owner_caller,
            CreateMemoryRequest {
                memory_id: Some("mem_t802_real_01".to_owned()),
                subject: "Risk discipline".to_owned(),
                content: "Review concentration weekly.".to_owned(),
                scope: MemoryScope::RoomShared,
                room_id: Some(live_room_id.clone()),
                bot_id: None,
                visibility: None,
                origin_evidence_ref: None,
                capture_method: Some(MemoryCaptureMethod::ExplicitUserSave),
                confidence: None,
                expires_at: None,
                allow_bot_inferred_opt_in: false,
                now: T_PLUS_5M.to_owned(),
                timestamp_epoch_ms: T0_MS + 300_000,
            },
        )
        .await
        .expect("create room-scoped memory");
    let disclosure_store = DisclosureStore::new(env.pool.clone(), PolicyMode::Synthetic);
    disclosure_store
        .append_service_revoked_event(
            &live_room_id,
            &owner_pid,
            "bnd_t802_live_01",
            ServiceProviderKind::Portfolio,
            VaultStatus::Revoked,
            ServiceConnectionStatus::Revoked,
            1,
            1,
            1,
            0,
            T_PLUS_10M,
        )
        .await
        .expect("append service.revoked");

    let live_replay = recovery_store
        .replay_room_history_readonly(
            &owner_pid,
            &live_room_id,
            Some(ReplayCursor::Sequence(0)),
            replay_limits(),
        )
        .await
        .expect("replay real store-emitted room + privacy events");
    assert_eq!(live_replay.executions_initiated, 0);
    let live_types: Vec<&str> = live_replay.events.iter().map(|e| e.event_type()).collect();
    assert!(live_types.contains(&"room.updated"));
    assert!(live_types.contains(&"memory.updated"));
    assert!(live_types.contains(&"service.revoked"));
}

// ============================================================================
// Test 2: Saved-memory deletion + encrypted backup redaction preserve strict
//         #[serde(deny_unknown_fields)] deserialization & placeholders
// ============================================================================

#[tokio::test]
async fn saved_memory_deletion_and_backup_redaction_preserve_deny_unknown_fields_and_placeholders()
{
    let env = setup_env("memory-and-backup-redaction").await;
    let owner_pid = PrincipalId::parse(OWNER_ID).unwrap();
    let owner = resolved_human(OWNER_ID, "T802 Owner", PrincipalRole::Owner);
    let room_lifecycle = RoomLifecycleStore::new(env.pool.clone());

    let created = room_lifecycle
        .create_room(CreateRoomCommand {
            actor_principal_id: owner_pid.clone(),
            title: "Redaction Verification Room".to_owned(),
            purpose: Some("Test memory and backup redaction".to_owned()),
            profile: RoomProfile::General,
            room_kind: RoomKind::Persistent,
            preset_id: None,
            initial_bot_principal_ids: vec![],
            reply_policy: None,
            execution_limits: None,
            ttl_hours: None,
            acknowledge_temporary_exceptions: false,
            idempotency_key: IdempotencyKey::parse("idem-t802-redact-room").unwrap(),
            now: T0.to_owned(),
        })
        .await
        .expect("create room");
    let room_id = RoomId::parse(&created.room.room_id).unwrap();

    let canary_secret = "QUARTZ_T802_CANARY_SECRET_55443";
    let saved = env
        .memory_store
        .create_memory(
            &owner,
            CreateMemoryRequest {
                memory_id: Some("mem_t802_forget_01".to_owned()),
                subject: "Private limit".to_owned(),
                content: format!("Never expose {canary_secret}."),
                scope: MemoryScope::RoomShared,
                room_id: Some(room_id.clone()),
                bot_id: None,
                visibility: None,
                origin_evidence_ref: None,
                capture_method: Some(MemoryCaptureMethod::ExplicitUserSave),
                confidence: None,
                expires_at: None,
                allow_bot_inferred_opt_in: false,
                now: T0.to_owned(),
                timestamp_epoch_ms: T0_MS,
            },
        )
        .await
        .expect("create room-scoped memory")
        .memory;

    // Append contract-valid durable events whose payloads reference `saved.memory_id`
    // and carry sensitive text across core and runtime schemas (all deny_unknown_fields).
    let base_seq: i64 =
        sqlx::query_scalar("SELECT last_event_sequence FROM room_mutation_heads WHERE room_id = ?")
            .bind(room_id.as_str())
            .fetch_one(&env.pool)
            .await
            .expect("read room head seq");

    let ctb_payload = json!({
        "contribution_id": "ctb_t802_memref_01",
        "order": 1,
        "author": {
            "principal_id": OWNER_ID,
            "kind": "human",
            "display_name": "T802 Owner"
        },
        "contribution_kind": "message",
        "title": format!("Note referencing {}", saved.memory_id),
        "summary": format!("Discussion of {} ({canary_secret})", saved.memory_id),
        "status": "filed",
        "stance": null
    });
    let mandate_payload = json!({
        "artifact_id": "art_t802_mandate_01",
        "revision": 1,
        "risk_band": "moderate",
        "horizon": "12m",
        "coverage": "global",
        "summary": format!("Mandate citing {} with {canary_secret}", saved.memory_id),
        "rebrief_status": "completed",
        "superseded_artifact_id": null,
        "briefing_artifact_id": null
    });
    let tool_payload = json!({
        "tool_call_id": "tc_t802_memref_01",
        "run_id": "run_t802_memref_01",
        "turn_id": "trn_t802_memref_01",
        "bot_id": BOT_ID,
        "tool_id": "memory_read",
        "tool_version": "1.0.0",
        "status": "completed",
        "revision": 1,
        "execution_generation": 1,
        "execution_mode": "synthetic",
        "approval_id": null,
        "evidence_ids": [],
        "safe_input_summary": format!("Read {}", saved.memory_id),
        "outcome_summary": format!("Loaded {canary_secret}")
    });

    append_raw_event(
        &env.pool,
        room_id.as_str(),
        base_seq + 1,
        "evt_t802_memref_ctb",
        "contribution.created",
        "ctb_t802_memref_01",
        1,
        "submission",
        Some(OWNER_ID),
        T0,
        &ctb_payload.to_string(),
    )
    .await;
    append_raw_event(
        &env.pool,
        room_id.as_str(),
        base_seq + 2,
        "evt_t802_memref_mandate",
        "mandate.updated",
        "art_t802_mandate_01",
        1,
        "mutation",
        Some(OWNER_ID),
        T0,
        &mandate_payload.to_string(),
    )
    .await;
    append_raw_event(
        &env.pool,
        room_id.as_str(),
        base_seq + 3,
        "evt_t802_memref_tool",
        "toolcall.status",
        "tc_t802_memref_01",
        1,
        "system",
        Some(OWNER_ID),
        T0,
        &tool_payload.to_string(),
    )
    .await;

    // Take an encrypted backup BEFORE forgetting the memory so restore must reconcile
    // and redact `durable_events.payload_json` against `privacy-journal.sqlite3`.
    let backup_dir = env.dir.join("backups");
    std::fs::create_dir_all(&backup_dir).expect("create backup dir");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&backup_dir, std::fs::Permissions::from_mode(0o700))
            .expect("set private backup dir permissions");
    }
    let backup_path = backup_dir.join("pre-delete.tqbak");
    let master_key =
        BackupMasterKey::from_bytes(b"t802-backup-test-master-key-0123456789".to_vec())
            .expect("valid backup master key");
    let backup_receipt = create_encrypted_backup(
        &CreateEncryptedBackupRequest {
            source_store: env.store_path.clone(),
            destination: backup_path,
            mode: PolicyMode::Synthetic,
            retention_days: DEFAULT_BACKUP_RETENTION_DAYS,
            created_at: ts(T0),
            canary_markers: Vec::new(),
        },
        &master_key,
    )
    .await
    .expect("create pre-deletion encrypted backup");

    // Forget the memory and run PurgeWorker to redact replay payloads on the live store.
    env.coordinator
        .forget_memory(
            &env.memory_store,
            &owner,
            &saved.memory_id,
            ForgetMemoryRequest {
                expected_revision: Some(Revision::new(1).unwrap()),
                now: T_PLUS_5M.to_owned(),
                timestamp_epoch_ms: T0_MS + 300_000,
            },
        )
        .await
        .expect("forget memory");

    let worker = PurgeWorker::new(env.pool.clone(), env.journal.clone(), PolicyMode::Synthetic);
    let batch = worker.run_once(T_PLUS_10M).await.expect("purge worker run");
    assert_eq!(batch.completed_jobs, 1);
    assert_eq!(batch.failed_jobs, 0);

    // Helper verifying both live and backup-restored stores satisfy all replay & strict schema checks.
    async fn verify_redacted_store(
        pool: &SqlitePool,
        owner_pid: &PrincipalId,
        room_id: &RoomId,
        canary_secret: &str,
        label: &str,
    ) {
        let latest_seq: i64 = sqlx::query_scalar(
            "SELECT last_event_sequence FROM room_mutation_heads WHERE room_id = ?",
        )
        .bind(room_id.as_str())
        .fetch_one(pool)
        .await
        .expect("read room head");

        let event_store = EventStore::new(pool.clone());
        let committed = event_store
            .committed_range(room_id, 1, latest_seq)
            .await
            .unwrap_or_else(|e| panic!("{label}: committed_range must succeed: {e}"));
        assert_eq!(committed.len(), usize::try_from(latest_seq).unwrap());

        let window = match event_store
            .replay_at(
                owner_pid,
                room_id,
                Some(ReplayCursor::Sequence(0)),
                replay_limits(),
                ts(T_PLUS_10M),
            )
            .await
            .expect("open replay window")
        {
            ReplayDecision::Events(w) => w,
            ReplayDecision::Reset { reason, .. } => {
                panic!("{label}: unexpected replay reset {reason:?}")
            }
        };
        let page = match event_store
            .replay_page_at(
                owner_pid,
                room_id,
                window.replay_start_after(),
                window.latest_sequence(),
                replay_limits(),
                ts(T_PLUS_10M),
            )
            .await
            .expect("read replay page")
        {
            ReplayPageDecision::Events(p) => p.into_events(),
            ReplayPageDecision::Reset { reason } => {
                panic!("{label}: unexpected replay page reset {reason:?}")
            }
        };
        assert_eq!(page.len(), committed.len());

        let recovery_store = RunRecoveryStore::new(pool.clone());
        let recovery = recovery_store
            .replay_room_history_readonly(
                owner_pid,
                room_id,
                Some(ReplayCursor::Sequence(0)),
                replay_limits(),
            )
            .await
            .unwrap_or_else(|e| panic!("{label}: RunRecoveryStore replay must succeed: {e}"));
        assert_eq!(recovery.executions_initiated, 0);
        assert_eq!(recovery.events.len(), committed.len());

        let mut saw_redacted_ctb = false;
        let mut saw_redacted_mandate = false;
        let mut saw_redacted_tool = false;
        for event in &committed {
            assert!(
                !event.payload_json().contains(canary_secret),
                "{label}: canary secret leaked in {} ({})",
                event.event_id(),
                event.event_type()
            );
            let parsed: Value = serde_json::from_str(event.payload_json()).expect("valid json");
            assert!(
                parsed.get("redacted_for_deletion").is_none(),
                "{label}: new saved-memory redaction must not inject undeclared redacted_for_deletion into {}",
                event.event_type()
            );

            // Strictly validate every non-room event payload through NewEvent::new
            // (which deserializes every struct with #[serde(deny_unknown_fields)]).
            if !ROOM_DURABLE_EVENT_TYPES.contains(&event.event_type()) {
                NewEvent::new(
                    EventId::parse(event.event_id()).expect("valid event id"),
                    event.event_type(),
                    event.payload_json(),
                    event.occurred_at(),
                )
                .unwrap_or_else(|e| {
                    panic!(
                        "{label}: strict #[serde(deny_unknown_fields)] check failed for {}: {e}",
                        event.event_type()
                    )
                });
            }

            match event.event_id() {
                "evt_t802_memref_ctb" => {
                    assert_eq!(parsed["title"], REDACTED_DELETED_PLACEHOLDER);
                    assert_eq!(parsed["summary"], REDACTED_DELETED_PLACEHOLDER);
                    saw_redacted_ctb = true;
                }
                "evt_t802_memref_mandate" => {
                    assert_eq!(parsed["summary"], REDACTED_DELETED_PLACEHOLDER);
                    saw_redacted_mandate = true;
                }
                "evt_t802_memref_tool" => {
                    assert_eq!(parsed["safe_input_summary"], REDACTED_DELETED_PLACEHOLDER);
                    assert_eq!(parsed["outcome_summary"], REDACTED_DELETED_PLACEHOLDER);
                    saw_redacted_tool = true;
                }
                _ => {}
            }
        }
        assert!(saw_redacted_ctb, "{label}: missing redacted contribution");
        assert!(saw_redacted_mandate, "{label}: missing redacted mandate");
        assert!(saw_redacted_tool, "{label}: missing redacted toolcall");
    }

    // Verify live store after PurgeWorker redaction.
    verify_redacted_store(&env.pool, &owner_pid, &room_id, canary_secret, "live").await;

    // Restore pre-deletion backup reconciled against the live privacy journal.
    let restored_path = env.dir.join("restored-store.sqlite3");
    let restore_receipt = restore_encrypted_backup(
        &RestoreEncryptedBackupRequest {
            backup_path: backup_receipt.path,
            target_store_path: restored_path.clone(),
            journal_path: env.journal_path.clone(),
            mode: PolicyMode::Synthetic,
            now: ts(T_PLUS_10M),
            canary_markers: Vec::new(),
        },
        &master_key,
    )
    .await
    .expect("restore encrypted backup with journal reconciliation");
    assert!(
        restore_receipt.reconciliation.replay_events_scrubbed >= 3,
        "backup restore must scrub all 3 memory-referencing replay payloads"
    );

    let restored_pool = open_local(&restored_path, false)
        .await
        .expect("open restored store");
    verify_redacted_store(
        &restored_pool,
        &owner_pid,
        &room_id,
        canary_secret,
        "backup-restored",
    )
    .await;
    restored_pool.close().await;
}

// ============================================================================
// Test 3: Temporary-room purge & sweep replay cleanly with closed tombstones
// ============================================================================

#[tokio::test]
async fn temporary_room_purge_and_sweep_replay_cleanly_with_closed_schema_tombstones() {
    let env = setup_env("temp-room-purge-replay").await;
    let owner_pid = PrincipalId::parse(OWNER_ID).unwrap();
    let room_lifecycle = RoomLifecycleStore::new(env.pool.clone());

    // A. Temporary room purged via DeletionCoordinator + PurgeWorker (rewrites payloads
    //    into strict RedactedDeletionTombstone while keeping room_sequence contiguous).
    let temp_secret = "OBSIDIAN_T802_TEMP_ROOM_SECRET_77665";
    let created = room_lifecycle
        .create_room(CreateRoomCommand {
            actor_principal_id: owner_pid.clone(),
            title: "Temp Deal Room A".to_owned(),
            purpose: Some(format!("Sensitive {temp_secret}")),
            profile: RoomProfile::General,
            room_kind: RoomKind::Temporary,
            preset_id: None,
            initial_bot_principal_ids: vec![],
            reply_policy: None,
            execution_limits: None,
            ttl_hours: Some(24),
            acknowledge_temporary_exceptions: true,
            idempotency_key: IdempotencyKey::parse("idem-t802-temp-a").unwrap(),
            now: T0.to_owned(),
        })
        .await
        .expect("create temporary room A");
    let temp_room_a = RoomId::parse(&created.room.room_id).unwrap();

    let head_seq: i64 =
        sqlx::query_scalar("SELECT last_event_sequence FROM room_mutation_heads WHERE room_id = ?")
            .bind(temp_room_a.as_str())
            .fetch_one(&env.pool)
            .await
            .expect("read temp room head");

    append_raw_event(
        &env.pool,
        temp_room_a.as_str(),
        head_seq + 1,
        "evt_t802_temp_ctb_01",
        "contribution.created",
        "ctb_t802_temp_01",
        1,
        "submission",
        Some(OWNER_ID),
        T0,
        &json!({
            "contribution_id": "ctb_t802_temp_01",
            "order": 1,
            "author": {
                "principal_id": OWNER_ID,
                "kind": "human",
                "display_name": "T802 Owner"
            },
            "contribution_kind": "message",
            "title": "Temp title",
            "summary": format!("Temp body {temp_secret}"),
            "status": "filed",
            "stance": null
        })
        .to_string(),
    )
    .await;

    env.coordinator
        .expire_temporary_room(&temp_room_a, T_PLUS_25H)
        .await
        .expect("expire temporary room A");

    let worker = PurgeWorker::new(env.pool.clone(), env.journal.clone(), PolicyMode::Synthetic);
    let batch = worker
        .run_once(T_PLUS_25H_10M)
        .await
        .expect("purge temporary room A");
    assert_eq!(batch.completed_jobs, 1);
    assert_eq!(batch.failed_jobs, 0);

    // Retention floor invariant must remain valid after temporary-room replay purge.
    assert_retention_floor_matches(&env.pool, temp_room_a.as_str()).await;

    let latest_a: i64 =
        sqlx::query_scalar("SELECT last_event_sequence FROM room_mutation_heads WHERE room_id = ?")
            .bind(temp_room_a.as_str())
            .fetch_one(&env.pool)
            .await
            .expect("read temp room A latest seq");

    // EventStore::committed_range decodes all tombstoned + deletion.progressed events.
    let event_store = EventStore::new(env.pool.clone());
    let committed_a = event_store
        .committed_range(&temp_room_a, 1, latest_a)
        .await
        .expect("committed_range must decode tombstoned temporary room events");
    assert_eq!(committed_a.len(), usize::try_from(latest_a).unwrap());

    let expected_digest = compute_resource_digest(temp_room_a.as_str());
    let mut tombstone_count = 0usize;
    let mut saw_deletion_progressed = false;
    for event in &committed_a {
        assert!(
            !event.payload_json().contains(temp_secret),
            "temp room secret leaked in event {}",
            event.event_id()
        );
        if event.event_type() == "deletion.progressed" {
            saw_deletion_progressed = true;
            NewEvent::new(
                EventId::parse(event.event_id()).unwrap(),
                event.event_type(),
                event.payload_json(),
                event.occurred_at(),
            )
            .expect("deletion.progressed must remain strictly contract-valid");
        } else {
            let tombstone: RedactedDeletionTombstone = serde_json::from_str(event.payload_json())
                .expect("redacted temp room event must deserialize strictly as RedactedDeletionTombstone");
            assert!(tombstone.redacted_for_deletion);
            assert_eq!(tombstone.room_id_digest, expected_digest);
            assert_eq!(tombstone.purged_at, T_PLUS_25H_10M);
            tombstone_count += 1;
        }
    }
    assert!(tombstone_count >= 2);
    assert!(saw_deletion_progressed);

    // EventDispatcher dispatches the tombstoned room with zero SequenceGap resets.
    let publisher = Arc::new(RecordingPublisher::default());
    let dispatcher = EventDispatcher::start(
        env.pool.clone(),
        Arc::clone(&publisher) as Arc<dyn CommittedEventPublisher>,
        Duration::from_millis(20),
    );
    dispatcher.handle().wake();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if publisher
                .published_events()
                .iter()
                .filter(|e| e.room_id() == &temp_room_a)
                .count()
                == committed_a.len()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("dispatcher must publish tombstoned temporary room events");
    drop(dispatcher);
    assert!(
        publisher
            .resets()
            .iter()
            .all(|(rid, _)| rid != &temp_room_a),
        "zero SequenceGap resets allowed on purged temporary room"
    );

    // RunRecoveryStore replays the purged temporary room cleanly with zero executions.
    let recovery_store = RunRecoveryStore::new(env.pool.clone());
    let recovered_a = recovery_store
        .replay_room_history_readonly(
            &owner_pid,
            &temp_room_a,
            Some(ReplayCursor::Sequence(0)),
            replay_limits(),
        )
        .await
        .expect("RunRecoveryStore must replay tombstoned temporary room cleanly");
    assert_eq!(recovered_a.executions_initiated, 0);
    assert_eq!(recovered_a.events.len(), committed_a.len());

    // B. Temporary room swept via RoomLifecycleStore::sweep_expired_temporary_rooms
    //    retains a valid `room.expired` tombstone event with consistent retention floor.
    let created_b = room_lifecycle
        .create_room(CreateRoomCommand {
            actor_principal_id: owner_pid.clone(),
            title: "Temp Deal Room B".to_owned(),
            purpose: Some("Swept room".to_owned()),
            profile: RoomProfile::General,
            room_kind: RoomKind::Temporary,
            preset_id: None,
            initial_bot_principal_ids: vec![],
            reply_policy: None,
            execution_limits: None,
            ttl_hours: Some(24),
            acknowledge_temporary_exceptions: true,
            idempotency_key: IdempotencyKey::parse("idem-t802-temp-b").unwrap(),
            now: T0.to_owned(),
        })
        .await
        .expect("create temporary room B");
    let temp_room_b = RoomId::parse(&created_b.room.room_id).unwrap();

    let swept = room_lifecycle
        .sweep_expired_temporary_rooms(T_PLUS_25H)
        .await
        .expect("sweep expired temporary rooms");
    assert!(
        swept
            .iter()
            .any(|r| r.tombstone.room_id == temp_room_b.as_str())
    );
    assert_retention_floor_matches(&env.pool, temp_room_b.as_str()).await;

    let latest_b: i64 =
        sqlx::query_scalar("SELECT last_event_sequence FROM room_mutation_heads WHERE room_id = ?")
            .bind(temp_room_b.as_str())
            .fetch_one(&env.pool)
            .await
            .expect("read temp room B latest seq");
    let retained_b = event_store
        .committed_range(&temp_room_b, latest_b, latest_b)
        .await
        .expect("decode room.expired after sweep");
    assert_eq!(retained_b.len(), 1);
    assert_eq!(retained_b[0].event_type(), "room.expired");

    let recovered_b = recovery_store
        .replay_room_history_readonly(
            &owner_pid,
            &temp_room_b,
            Some(ReplayCursor::Sequence(latest_b - 1)),
            replay_limits(),
        )
        .await
        .expect("RunRecoveryStore must replay swept room.expired cleanly");
    assert_eq!(recovered_b.executions_initiated, 0);
    assert_eq!(recovered_b.events.len(), 1);
    assert_eq!(recovered_b.events[0].event_type(), "room.expired");
}

// ============================================================================
// Test 4: Legacy row backward compatibility & fail-closed malformed rejection
// ============================================================================

#[tokio::test]
async fn legacy_persisted_redaction_backward_compatible_while_malformed_and_extra_fields_fail_closed()
 {
    let env = setup_env("legacy-and-fail-closed").await;
    let owner_pid = PrincipalId::parse(OWNER_ID).unwrap();
    let event_store = EventStore::new(env.pool.clone());
    let recovery_store = RunRecoveryStore::new(env.pool.clone());

    // 1. Backward-compatibility: pre-TQ-111 persisted saved-memory redaction row
    //    carrying ONLY `"redacted_for_deletion": true` alongside valid contract fields.
    let legacy_room_str = "room_t802_legacy_01";
    let legacy_room = RoomId::parse(legacy_room_str).unwrap();
    seed_raw_room(&env.pool, legacy_room_str).await;
    append_raw_event(
        &env.pool,
        legacy_room_str,
        1,
        "evt_t802_legacy_ctb",
        "contribution.created",
        "ctb_t802_legacy_01",
        1,
        "submission",
        Some(OWNER_ID),
        T0,
        &json!({
            "contribution_id": "ctb_t802_legacy_01",
            "order": 1,
            "author": {
                "principal_id": OWNER_ID,
                "kind": "human",
                "display_name": "T802 Owner"
            },
            "contribution_kind": "message",
            "title": "Legacy title",
            "summary": REDACTED_DELETED_PLACEHOLDER,
            "status": "filed",
            "stance": null,
            "redacted_for_deletion": true
        })
        .to_string(),
    )
    .await;

    let decoded_legacy = event_store
        .committed_range(&legacy_room, 1, 1)
        .await
        .expect("already-persisted legacy redacted row must remain backward-compatible");
    assert_eq!(decoded_legacy.len(), 1);
    let recovered_legacy = recovery_store
        .replay_room_history_readonly(
            &owner_pid,
            &legacy_room,
            Some(ReplayCursor::Sequence(0)),
            replay_limits(),
        )
        .await
        .expect("RunRecoveryStore must accept already-persisted legacy redacted row");
    assert_eq!(recovered_legacy.events.len(), 1);

    // 2. Database CHECK constraint rejects malformed / non-object JSON fail-closed.
    let check_room_str = "room_t802_check_01";
    seed_raw_room(&env.pool, check_room_str).await;
    for (idx, invalid_raw) in ["{not-valid-json", "[]"].iter().enumerate() {
        let res = sqlx::query(
            "INSERT INTO durable_events (
                 event_id, room_id, room_sequence, event_type, entity_id, entity_revision,
                 cause_kind, actor_principal_id, occurred_at, payload_json
             ) VALUES (?, ?, ?, 'contribution.created', 'room_t802_check_01', 1, 'mutation', ?, ?, ?)",
        )
        .bind(format!("evt_check_bad_{idx}"))
        .bind(check_room_str)
        .bind((idx as i64) + 1)
        .bind(OWNER_ID)
        .bind(T0)
        .bind(*invalid_raw)
        .execute(&env.pool)
        .await;
        assert!(
            res.is_err(),
            "SQLite CHECK constraint must reject invalid payload_json: {invalid_raw}"
        );
    }

    // 3. Fail-closed decoder cases: extra fields alongside `redacted_for_deletion: true`,
    //    wrong digest, false flag, invalid timestamp, unknown fields, and undeclared event types
    //    MUST ALL fail closed with CorruptData in both EventStore and RunRecoveryStore.
    let bad_cases: Vec<(&str, &str, &str, i64, String)> = vec![
        (
            "tombstone_extra_field",
            "contribution.created",
            "ctb_bad_03",
            1,
            json!({
                "redacted_for_deletion": true,
                "room_id_digest": compute_resource_digest("room_t802_bad_tombstone_extra_field"),
                "purged_at": T_PLUS_10M,
                "extra_field": "must_fail_closed"
            })
            .to_string(),
        ),
        (
            "tombstone_false_flag",
            "contribution.created",
            "ctb_bad_04",
            1,
            json!({
                "redacted_for_deletion": false,
                "room_id_digest": compute_resource_digest("room_t802_bad_tombstone_false_flag"),
                "purged_at": T_PLUS_10M
            })
            .to_string(),
        ),
        (
            "tombstone_wrong_digest",
            "contribution.created",
            "ctb_bad_05",
            1,
            json!({
                "redacted_for_deletion": true,
                "room_id_digest": compute_resource_digest("room_some_other_room"),
                "purged_at": T_PLUS_10M
            })
            .to_string(),
        ),
        (
            "tombstone_bad_timestamp",
            "contribution.created",
            "ctb_bad_06",
            1,
            json!({
                "redacted_for_deletion": true,
                "room_id_digest": compute_resource_digest("room_t802_bad_tombstone_bad_timestamp"),
                "purged_at": "2026-04-01T10:00:00+02:00"
            })
            .to_string(),
        ),
        (
            "arbitrary_object_with_redacted_flag",
            "contribution.created",
            "ctb_bad_07",
            1,
            json!({
                "redacted_for_deletion": true,
                "arbitrary": "must_fail_closed"
            })
            .to_string(),
        ),
        (
            "legacy_ctb_with_extra_unknown_field",
            "contribution.created",
            "ctb_bad_08",
            1,
            json!({
                "contribution_id": "ctb_bad_08",
                "order": 1,
                "author": {
                    "principal_id": OWNER_ID,
                    "kind": "human",
                    "display_name": "T802 Owner"
                },
                "contribution_kind": "message",
                "title": "Legacy title",
                "summary": REDACTED_DELETED_PLACEHOLDER,
                "status": "filed",
                "stance": null,
                "redacted_for_deletion": true,
                "injected_extra": "must_fail_closed"
            })
            .to_string(),
        ),
        (
            "legacy_room_with_extra_unknown_field",
            "room.updated",
            "room_t802_bad_legacy_room_with_extra_unknown_field",
            1,
            json!({
                "room_id": "room_t802_bad_legacy_room_with_extra_unknown_field",
                "revision": 1,
                "room_kind": "persistent",
                "room_status": "active",
                "policy_revision": 1,
                "roster_revision": 1,
                "redacted_for_deletion": true,
                "injected_extra": "must_fail_closed"
            })
            .to_string(),
        ),
        (
            "undeclared_event_type",
            "privacy.undeclared",
            "mem_bad_09",
            1,
            json!({
                "memory_id": "mem_bad_09"
            })
            .to_string(),
        ),
    ];

    for (name, event_type, entity_id, rev, payload_json) in bad_cases {
        let bad_room_str = format!("room_t802_bad_{name}");
        let bad_room = RoomId::parse(&bad_room_str).unwrap();
        seed_raw_room(&env.pool, &bad_room_str).await;
        append_raw_event(
            &env.pool,
            &bad_room_str,
            1,
            &format!("evt_bad_{name}"),
            event_type,
            entity_id,
            rev,
            "mutation",
            Some(OWNER_ID),
            T0,
            &payload_json,
        )
        .await;

        let es_err = event_store
            .committed_range(&bad_room, 1, 1)
            .await
            .expect_err(&format!("EventStore must reject {name}"));
        assert!(
            matches!(es_err, EventStoreError::CorruptData(_)),
            "EventStore must fail closed with CorruptData for {name}, got: {es_err:?}"
        );

        let rr_err = recovery_store
            .replay_room_history_readonly(
                &owner_pid,
                &bad_room,
                Some(ReplayCursor::Sequence(0)),
                replay_limits(),
            )
            .await
            .expect_err(&format!("RunRecoveryStore must reject {name}"));
        assert!(
            matches!(
                rr_err,
                RunRecoveryError::EventStore(EventStoreError::CorruptData(_))
            ),
            "RunRecoveryStore must fail closed with CorruptData for {name}, got: {rr_err:?}"
        );
    }
}
