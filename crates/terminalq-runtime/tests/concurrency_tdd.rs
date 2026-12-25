#![forbid(unsafe_code)]

use serde_json::{Value, json};
use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use terminalq_domain::authorization::{AccessAction, authorize_room};
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::ids::{EventId, IdempotencyKey, Revision};
use terminalq_domain::room::{ResourceId, Room, RoomId};
use terminalq_runtime::fixture::night_wire_scenario;
use terminalq_runtime::ids::ScriptedIdentifiers;
use terminalq_runtime::night_wire::SubmissionStatus;
use terminalq_runtime::submission::{
    NIGHT_WIRE_STARTER_PROMPT, NightWireSubmissionService, ProgressSchedule, SubmissionCommand,
    SubmissionError, SyntheticSubmissionStore,
};
use terminalq_runtime::synthetic::{
    ScriptedScheduler, SyntheticError, SyntheticEventType, SyntheticJob, SyntheticPlan,
    SyntheticRuntime,
};
use terminalq_store::idempotency::RequestFingerprint;
use terminalq_store::tx::{
    AtomicMutationStore, CreateResourceMutation, MutationError, NewEvent, UpdateResourceMutation,
};
use tokio::sync::{Barrier, Notify};

static NEXT_TEST_DB: AtomicU64 = AtomicU64::new(1);

struct IsolatedRuntimeStore {
    root: PathBuf,
    store_path: PathBuf,
    live_store_path: PathBuf,
    pool: SqlitePool,
    store: AtomicMutationStore,
}

impl Drop for IsolatedRuntimeStore {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl IsolatedRuntimeStore {
    async fn create(label: &str) -> Self {
        let nonce = NEXT_TEST_DB.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "terminalq-runtime-concurrency-{label}-{}-{nonce}",
            std::process::id()
        ));
        let store_path = root.join("synthetic").join("store.sqlite3");
        let live_store_path = root.join("live").join("store.sqlite3");
        std::fs::create_dir_all(store_path.parent().expect("synthetic root"))
            .expect("create synthetic root");
        std::fs::create_dir_all(live_store_path.parent().expect("live root"))
            .expect("create live root");

        let pool = open_pool(&store_path).await;
        let store = AtomicMutationStore::new(pool.clone());
        store.initialize().await.expect("initialize mutation store");

        for (id, kind, name) in [
            ("prn_owner_human", "human", "Demo Owner"),
            ("prn_collaborator_human", "human", "Synthetic Analyst"),
            ("prn_wire_bot", "bot", "Desk Wire"),
            ("prn_risk_bot", "bot", "Risk Desk"),
            ("prn_synth_bot", "bot", "Synthesis Desk"),
            ("prn_outsider_human", "human", "Synthetic Outsider"),
        ] {
            sqlx::query(
                "INSERT INTO principals (id, kind, display_name, created_at) \
                 VALUES (?, ?, ?, '2026-01-10T09:00:00Z')",
            )
            .bind(id)
            .bind(kind)
            .bind(name)
            .execute(&pool)
            .await
            .expect("seed principal");
        }

        for (room_id, title) in [
            ("room_night_wire", "Night Wire"),
            ("room_alpha", "Competing Room Alpha"),
            ("room_beta", "Competing Room Beta"),
            ("room_gamma", "Competing Room Gamma"),
            ("room_collab", "Bounded Collaboration Room"),
        ] {
            sqlx::query(
                "INSERT INTO rooms (id, owner_principal_id, title, created_at) \
                 VALUES (?, 'prn_owner_human', ?, '2026-01-10T09:00:00Z')",
            )
            .bind(room_id)
            .bind(title)
            .execute(&pool)
            .await
            .expect("seed room");
            for member in [
                "prn_collaborator_human",
                "prn_wire_bot",
                "prn_risk_bot",
                "prn_synth_bot",
            ] {
                sqlx::query(
                    "INSERT INTO room_members (room_id, principal_id, role) \
                     VALUES (?, ?, 'member')",
                )
                .bind(room_id)
                .bind(member)
                .execute(&pool)
                .await
                .expect("seed member");
            }
        }

        Self {
            root,
            store_path,
            live_store_path,
            pool,
            store,
        }
    }

    fn submission_service(&self, schedule: ProgressSchedule) -> NightWireSubmissionService {
        let capability = SyntheticSubmissionStore::from_isolated_paths_with_store(
            &self.store_path,
            &self.live_store_path,
            self.store.clone(),
        )
        .expect("bind isolated synthetic submission store");
        NightWireSubmissionService::with_progress_schedule(capability, schedule)
    }

    fn immediate_service(&self) -> NightWireSubmissionService {
        self.submission_service(ProgressSchedule::ObservationWindow(Duration::ZERO))
    }

    async fn reopen_service(&mut self) -> NightWireSubmissionService {
        self.pool.close().await;
        let reopened_pool = open_pool(&self.store_path).await;
        let reopened_store = AtomicMutationStore::new(reopened_pool.clone());
        reopened_store
            .initialize()
            .await
            .expect("reinitialize reopened store");
        self.pool = reopened_pool;
        self.store = reopened_store;
        self.immediate_service()
    }
}

async fn open_pool(path: &Path) -> SqlitePool {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .foreign_keys(true)
        .journal_mode(SqliteJournalMode::Wal)
        .busy_timeout(Duration::from_secs(5));
    SqlitePoolOptions::new()
        .max_connections(4)
        .connect_with(options)
        .await
        .expect("open SQLite WAL pool")
}

fn command_for(
    actor_principal_id: &str,
    prompt: &str,
    idempotency_key: &str,
    expected_revision: Option<u64>,
) -> SubmissionCommand {
    SubmissionCommand {
        room_id: "room_night_wire".to_owned(),
        actor_principal_id: actor_principal_id.to_owned(),
        prompt: prompt.to_owned(),
        idempotency_key: idempotency_key.to_owned(),
        expected_revision,
    }
}

fn domain_principal(id: &str, kind: PrincipalKind, display_name: &str) -> Principal {
    Principal::new(
        PrincipalId::parse(id).expect("principal id"),
        kind,
        display_name,
    )
    .expect("domain principal")
}

/// Bounded handoff attempt validated against domain authorization, handoff
/// depth budget, recursive delegation guard, and atomic SQLite CAS revision.
#[derive(Debug, Clone)]
struct HandoffRequest {
    room_id: String,
    contribution_id: String,
    event_id: String,
    idempotency_key: String,
    from_actor: String,
    to_bot: Principal,
    to_handle: String,
    root_submission_id: String,
    parent_contribution_id: String,
    prior_chain: Vec<String>,
    handoff_depth: usize,
    order: u64,
    expected_room_revision: Revision,
    title: String,
    summary: String,
    occurred_at: String,
}

#[derive(Debug, PartialEq, Eq)]
enum HandoffRejection {
    MaxHandoffsExceeded { depth: usize, max_handoffs: usize },
    RecursiveDelegation { target: String },
    Unauthorized(String),
    StaleRevision { expected: u64, actual: u64 },
    Other(String),
}

async fn commit_bounded_handoff(
    store: &AtomicMutationStore,
    room: &Room,
    max_handoffs: usize,
    request: HandoffRequest,
) -> Result<Revision, HandoffRejection> {
    if request.handoff_depth > max_handoffs {
        return Err(HandoffRejection::MaxHandoffsExceeded {
            depth: request.handoff_depth,
            max_handoffs,
        });
    }
    if request.to_bot.id().as_str() == request.from_actor
        || request
            .prior_chain
            .iter()
            .any(|visited| visited == request.to_bot.id().as_str())
    {
        return Err(HandoffRejection::RecursiveDelegation {
            target: request.to_bot.id().to_string(),
        });
    }
    authorize_room(&request.to_bot, room, AccessAction::Mutate)
        .map_err(|error| HandoffRejection::Unauthorized(error.to_string()))?;

    let mut delegation_chain = request.prior_chain.clone();
    delegation_chain.push(request.to_bot.id().to_string());

    let event_payload = json!({
        "contribution_id": request.contribution_id,
        "order": request.order,
        "author": {
            "principal_id": request.to_bot.id().as_str(),
            "kind": "bot",
            "display_name": request.to_bot.display_name(),
            "handle": request.to_handle,
        },
        "contribution_kind": "dispatch",
        "title": request.title,
        "summary": request.summary,
        "status": "filed",
        "stance": "challenges",
    });
    let state_json = json!({
        "kind": "handoff_contribution",
        "contribution_id": request.contribution_id,
        "author_principal_id": request.to_bot.id().as_str(),
        "causation": {
            "root_submission_id": request.root_submission_id,
            "parent_contribution_id": request.parent_contribution_id,
            "delegated_by": request.from_actor,
            "handoff_depth": request.handoff_depth,
            "delegation_chain": delegation_chain,
        },
    })
    .to_string();
    let fingerprint = RequestFingerprint::from_bytes(
        format!(
            "{}:{}:{}:{}",
            request.room_id,
            request.contribution_id,
            request.parent_contribution_id,
            request.handoff_depth
        )
        .as_bytes(),
    );
    let event = NewEvent::new(
        EventId::parse(&request.event_id).expect("handoff event id"),
        "contribution.created",
        event_payload.to_string(),
        &request.occurred_at,
    )
    .expect("valid contribution.created event");

    let mutation = CreateResourceMutation {
        actor_principal_id: request.to_bot.id().clone(),
        operation: "collaboration.handoff".to_owned(),
        idempotency_key: IdempotencyKey::parse(&request.idempotency_key).expect("handoff key"),
        request_fingerprint: fingerprint,
        room_id: RoomId::parse(&request.room_id).expect("room id"),
        resource_id: ResourceId::parse(&request.contribution_id).expect("contribution id"),
        expected_room_revision: Some(request.expected_room_revision),
        unmatchable_expected_room_revision: None,
        final_room_revision_json_pointer: None,
        state_json,
        occurred_at: request.occurred_at,
        events: vec![event],
    };

    match store.create_resource(mutation).await {
        Ok(outcome) => Ok(outcome.receipt().room_revision()),
        Err(MutationError::StaleRevision { expected, actual }) => {
            Err(HandoffRejection::StaleRevision {
                expected: expected.get(),
                actual: actual.get(),
            })
        }
        Err(MutationError::ActorNotRoomMember) => Err(HandoffRejection::Unauthorized(
            "actor not room member".to_owned(),
        )),
        Err(other) => Err(HandoffRejection::Other(other.to_string())),
    }
}

#[tokio::test]
async fn identical_submissions_racing_and_retrying_after_lost_ack_execute_once() {
    const RACERS: usize = 8;
    let mut db = IsolatedRuntimeStore::create("identical-race").await;
    let service = db.immediate_service();
    let barrier = Arc::new(Barrier::new(RACERS));

    let mut handles = Vec::with_capacity(RACERS);
    for _ in 0..RACERS {
        let svc = service.clone();
        let start = Arc::clone(&barrier);
        handles.push(tokio::spawn(async move {
            start.wait().await;
            svc.submit(command_for(
                "prn_owner_human",
                NIGHT_WIRE_STARTER_PROMPT,
                "race-same:0001",
                Some(0),
            ))
            .await
        }));
    }

    let mut results = Vec::with_capacity(RACERS);
    for handle in handles {
        let result = handle
            .await
            .expect("racer task joins")
            .expect("identical racing submission succeeds");
        results.push(result);
    }

    let canonical = &results[0];
    assert_eq!(canonical.status, SubmissionStatus::Filed);
    assert_eq!(canonical.revision, 5);
    for result in &results[1..] {
        assert_eq!(
            result, canonical,
            "every concurrent identical submission must receive the exact same committed result"
        );
    }

    let room = RoomId::parse("room_night_wire").unwrap();
    assert_eq!(db.store.room_revision(&room).await.unwrap().get(), 5);
    let durable = db.store.committed_events(&room, 0).await.unwrap();
    assert_eq!(durable.len(), 12);
    assert_eq!(
        durable
            .iter()
            .map(|e| e.room_sequence())
            .collect::<Vec<_>>(),
        (1..=12).collect::<Vec<_>>()
    );
    assert!(
        durable
            .iter()
            .all(|e| e.actor_principal_id().map(PrincipalId::as_str) == Some("prn_owner_human"))
    );
    assert!(durable.iter().all(|e| e.cause_kind() == "mutation"));

    // Simulate client losing acknowledgement and retrying after closing & reopening the store.
    drop(service);
    let reopened_service = db.reopen_service().await;
    let lost_ack_retry = reopened_service
        .submit(command_for(
            "prn_owner_human",
            NIGHT_WIRE_STARTER_PROMPT,
            "race-same:0001",
            Some(0),
        ))
        .await
        .expect("retry after lost acknowledgement replays original commit");
    assert_eq!(&lost_ack_retry, canonical);
    assert_eq!(db.store.room_revision(&room).await.unwrap().get(), 5);
    assert_eq!(db.store.committed_events(&room, 0).await.unwrap().len(), 12);
    drop(reopened_service);

    // Simulate client disconnect mid-flight while staged progress is durable, then
    // reconcile orphaned progress and verify subsequent client retry replays cleanly.
    let db_orphan = IsolatedRuntimeStore::create("lost-ack-staged").await;
    let gate = Arc::new(Notify::new());
    let gated_service = db_orphan.submission_service(ProgressSchedule::Gate(Arc::clone(&gate)));
    let task_service = gated_service.clone();
    let in_flight = tokio::spawn(async move {
        task_service
            .submit(command_for(
                "prn_owner_human",
                NIGHT_WIRE_STARTER_PROMPT,
                "lost-ack-staged:0001",
                Some(0),
            ))
            .await
    });

    // Wait deterministically (with generous wall-clock timeout) until staged progress
    // is durably committed in SQLite.
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let events = db_orphan.store.committed_events(&room, 0).await.unwrap();
            if events.len() >= 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("staged progress events must commit durably");
    assert!(
        !in_flight.is_finished(),
        "gated submission must still be paused before finalization"
    );

    // Abort caller before finalization completes (process crash / lost connection).
    in_flight.abort();
    let _ = in_flight.await;

    let recovery_service = db_orphan.immediate_service();
    let reconciled = recovery_service
        .reconcile_orphaned_progress()
        .await
        .expect("reconcile orphaned staged progress");
    assert_eq!(reconciled, 1);
    assert_eq!(
        recovery_service
            .reconcile_orphaned_progress()
            .await
            .expect("second reconciliation is a no-op"),
        0
    );

    // Client retries with original idempotency key and expected_revision after disconnect.
    let retry_after_reconcile = recovery_service
        .submit(command_for(
            "prn_owner_human",
            NIGHT_WIRE_STARTER_PROMPT,
            "lost-ack-staged:0001",
            Some(0),
        ))
        .await
        .expect("retry after staged reconciliation replays committed result");
    assert_eq!(retry_after_reconcile.status, SubmissionStatus::Filed);
    assert_eq!(retry_after_reconcile.revision, 5);
    assert_eq!(db_orphan.store.room_revision(&room).await.unwrap().get(), 5);
    assert_eq!(
        db_orphan
            .store
            .committed_events(&room, 0)
            .await
            .unwrap()
            .len(),
        12
    );

    // Wake any detached finalization task waiting on `gate` so it exits cleanly before closing.
    gate.notify_one();
    tokio::task::yield_now().await;
    db_orphan.pool.close().await;
    db.pool.close().await;
}

#[tokio::test]
async fn actor_scoped_idempotency_isolates_distinct_actors_and_rejects_same_actor_conflicts() {
    let db = IsolatedRuntimeStore::create("actor-scope").await;
    let service = db.immediate_service();
    let shared_key = "actor-scoped-key:0001";

    // Two distinct authorized actors race using the EXACT same idempotency key.
    let barrier = Arc::new(Barrier::new(2));
    let owner_svc = service.clone();
    let collab_svc = service.clone();
    let b1 = Arc::clone(&barrier);
    let b2 = Arc::clone(&barrier);

    let owner_task = tokio::spawn(async move {
        b1.wait().await;
        owner_svc
            .submit(command_for(
                "prn_owner_human",
                NIGHT_WIRE_STARTER_PROMPT,
                shared_key,
                None,
            ))
            .await
    });
    let collab_task = tokio::spawn(async move {
        b2.wait().await;
        collab_svc
            .submit(command_for(
                "prn_collaborator_human",
                NIGHT_WIRE_STARTER_PROMPT,
                shared_key,
                None,
            ))
            .await
    });

    let owner_res = owner_task
        .await
        .unwrap()
        .expect("owner submission succeeds with shared key");
    let collab_res = collab_task
        .await
        .unwrap()
        .expect("collaborator submission succeeds independently with same key");

    assert_ne!(
        owner_res.submission_id, collab_res.submission_id,
        "idempotency scope must isolate distinct actors"
    );
    assert_ne!(owner_res.artifact_ids, collab_res.artifact_ids);
    assert_ne!(owner_res.revision, collab_res.revision);

    let room = RoomId::parse("room_night_wire").unwrap();
    assert_eq!(db.store.room_revision(&room).await.unwrap().get(), 10);
    let events = db.store.committed_events(&room, 0).await.unwrap();
    assert_eq!(events.len(), 24);
    assert_eq!(
        events
            .iter()
            .filter(|e| e.actor_principal_id().map(PrincipalId::as_str) == Some("prn_owner_human"))
            .count(),
        12
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| e.actor_principal_id().map(PrincipalId::as_str)
                == Some("prn_collaborator_human"))
            .count(),
        12
    );

    // Each actor replaying the shared key receives only their own result.
    let owner_replay = service
        .submit(command_for(
            "prn_owner_human",
            NIGHT_WIRE_STARTER_PROMPT,
            shared_key,
            None,
        ))
        .await
        .expect("owner replay");
    let collab_replay = service
        .submit(command_for(
            "prn_collaborator_human",
            NIGHT_WIRE_STARTER_PROMPT,
            shared_key,
            None,
        ))
        .await
        .expect("collaborator replay");
    assert_eq!(owner_replay, owner_res);
    assert_eq!(collab_replay, collab_res);

    // Same actor reusing the key with conflicting input fails with IdempotencyConflict
    // while leaving the other actor's key and durable events untouched.
    let owner_conflict = service
        .submit(command_for(
            "prn_owner_human",
            "Should I trade live equity shares today?",
            shared_key,
            None,
        ))
        .await
        .expect_err("same actor reusing key with different prompt must conflict");
    assert!(matches!(
        owner_conflict,
        SubmissionError::IdempotencyConflict
    ));
    assert_eq!(db.store.room_revision(&room).await.unwrap().get(), 10);
    assert_eq!(db.store.committed_events(&room, 0).await.unwrap().len(), 24);

    // Concurrent race of conflicting prompts from the same actor on a fresh key:
    // exactly one commits and the conflicting racer is rejected with IdempotencyConflict.
    let race_barrier = Arc::new(Barrier::new(2));
    let r1 = service.clone();
    let r2 = service.clone();
    let rb1 = Arc::clone(&race_barrier);
    let rb2 = Arc::clone(&race_barrier);
    let conflict_key = "same-actor-conflict:0001";

    let supported_racer = tokio::spawn(async move {
        rb1.wait().await;
        r1.submit(command_for(
            "prn_owner_human",
            NIGHT_WIRE_STARTER_PROMPT,
            conflict_key,
            None,
        ))
        .await
    });
    let unsupported_racer = tokio::spawn(async move {
        rb2.wait().await;
        r2.submit(command_for(
            "prn_owner_human",
            "Give me live market order execution.",
            conflict_key,
            None,
        ))
        .await
    });

    let left = supported_racer.await.unwrap();
    let right = unsupported_racer.await.unwrap();
    let ok_count = [&left, &right].iter().filter(|res| res.is_ok()).count();
    let conflict_count = [&left, &right]
        .iter()
        .filter(|res| matches!(res, Err(SubmissionError::IdempotencyConflict)))
        .count();
    assert_eq!(ok_count, 1, "exactly one conflicting racer may commit");
    assert_eq!(
        conflict_count, 1,
        "conflicting concurrent racer must fail with IdempotencyConflict"
    );

    let expected_final_rev = match (&left, &right) {
        (Ok(res), _) if res.status == SubmissionStatus::Filed => 15,
        (_, Ok(res)) if res.status == SubmissionStatus::Unsupported => 11,
        _ => unreachable!("one racer must have committed"),
    };
    let expected_final_events = if expected_final_rev == 15 { 36 } else { 25 };
    assert_eq!(
        db.store.room_revision(&room).await.unwrap().get(),
        expected_final_rev
    );
    assert_eq!(
        db.store.committed_events(&room, 0).await.unwrap().len(),
        expected_final_events
    );

    db.pool.close().await;
}

#[tokio::test]
async fn competing_revision_guards_serialize_and_preserve_atomic_state_transitions() {
    const WRITERS: usize = 6;
    let db = IsolatedRuntimeStore::create("competing-revisions").await;
    let service = db.immediate_service();
    let barrier = Arc::new(Barrier::new(WRITERS));

    let mut tasks = Vec::with_capacity(WRITERS);
    for idx in 0..WRITERS {
        let svc = service.clone();
        let start = Arc::clone(&barrier);
        let actor = if idx % 2 == 0 {
            "prn_owner_human"
        } else {
            "prn_collaborator_human"
        };
        let key = format!("rev-guard-race:{idx:04}");
        tasks.push(tokio::spawn(async move {
            start.wait().await;
            svc.submit(command_for(actor, NIGHT_WIRE_STARTER_PROMPT, &key, Some(0)))
                .await
        }));
    }

    let mut winners = Vec::new();
    let mut stale_count = 0usize;
    for task in tasks {
        match task.await.unwrap() {
            Ok(res) => winners.push(res),
            Err(SubmissionError::StaleRevision {
                expected: 0,
                actual,
            }) => {
                assert!(
                    actual >= 1,
                    "stale actual revision must reflect winner progress"
                );
                stale_count += 1;
            }
            Err(other) => panic!("unexpected competing revision error: {other}"),
        }
    }
    assert_eq!(
        winners.len(),
        1,
        "only one guarded writer at revision 0 may win"
    );
    assert_eq!(stale_count, WRITERS - 1);
    assert_eq!(winners[0].revision, 5);

    let room = RoomId::parse("room_night_wire").unwrap();
    assert_eq!(db.store.room_revision(&room).await.unwrap().get(), 5);
    assert_eq!(db.store.committed_events(&room, 0).await.unwrap().len(), 12);

    // Now test concurrent compare-and-swap resource updates on `room_collab` while a
    // concurrent snapshot reader continuously asserts atomic metadata/resource coherence.
    let collab_room = RoomId::parse("room_collab").unwrap();
    let target_resource = ResourceId::parse("submission_cas_target").unwrap();
    db.store
        .create_resource(CreateResourceMutation {
            actor_principal_id: PrincipalId::parse("prn_owner_human").unwrap(),
            operation: "cas.seed".to_owned(),
            idempotency_key: IdempotencyKey::parse("cas-seed:0001").unwrap(),
            request_fingerprint: RequestFingerprint::from_bytes(b"cas-seed"),
            room_id: collab_room.clone(),
            resource_id: target_resource.clone(),
            expected_room_revision: Some(Revision::zero()),
            unmatchable_expected_room_revision: None,
            final_room_revision_json_pointer: Some("/room_revision".to_owned()),
            state_json: json!({"status": "seeded", "room_revision": 0}).to_string(),
            occurred_at: "2026-01-15T14:00:00Z".to_owned(),
            events: vec![
                NewEvent::new(
                    EventId::parse("evt_cas.seed").unwrap(),
                    "submission.filing",
                    json!({
                        "submission_id": "submission_cas_target",
                        "step_id": "step_seed",
                        "label": "Seeded target",
                        "status": "pending",
                    })
                    .to_string(),
                    "2026-01-15T14:00:00Z",
                )
                .unwrap(),
            ],
        })
        .await
        .expect("seed CAS target resource");

    let reader_store = db.store.clone();
    let reader_room = collab_room.clone();
    let reader_stop = Arc::new(Notify::new());
    let reader_stop_signal = Arc::clone(&reader_stop);
    let reader_task = tokio::spawn(async move {
        let mut observed_revisions = Vec::new();
        loop {
            let snap = reader_store
                .authorized_room_snapshot(
                    &reader_room,
                    &PrincipalId::parse("prn_owner_human").unwrap(),
                )
                .await
                .expect("consistent authorized snapshot");
            let meta_rev = snap.metadata().revision().get();
            assert_eq!(snap.resources().len(), 1);
            let res_json: Value = serde_json::from_str(snap.resources()[0].state_json()).unwrap();
            assert_eq!(
                res_json["room_revision"].as_u64(),
                Some(meta_rev),
                "snapshot metadata revision and resource state must never tear"
            );
            assert_eq!(
                snap.metadata().last_event_sequence(),
                i64::try_from(meta_rev).unwrap()
            );
            if let Some(&prev) = observed_revisions.last() {
                assert!(meta_rev >= prev, "snapshot revision must never regress");
            }
            observed_revisions.push(meta_rev);

            if tokio::time::timeout(Duration::from_millis(1), reader_stop_signal.notified())
                .await
                .is_ok()
            {
                break;
            }
        }
        observed_revisions
    });

    // Run 3 rounds of 6 competing CAS updates; exactly 1 must win per round.
    for round in 1_u64..=3 {
        let expected_rev = Revision::new(round).unwrap();
        let round_barrier = Arc::new(Barrier::new(WRITERS));
        let mut round_tasks = Vec::with_capacity(WRITERS);
        for writer in 0..WRITERS {
            let st = db.store.clone();
            let rm = collab_room.clone();
            let res = target_resource.clone();
            let start = Arc::clone(&round_barrier);
            round_tasks.push(tokio::spawn(async move {
                start.wait().await;
                st.update_resource(UpdateResourceMutation {
                    actor_principal_id: PrincipalId::parse(if writer % 2 == 0 {
                        "prn_owner_human"
                    } else {
                        "prn_collaborator_human"
                    })
                    .unwrap(),
                    room_id: rm,
                    resource_id: res,
                    expected_room_revision: Some(expected_rev),
                    final_room_revision_json_pointer: Some("/room_revision".to_owned()),
                    state_json: json!({
                        "status": "updated",
                        "round": round,
                        "writer": writer,
                        "room_revision": 0,
                    })
                    .to_string(),
                    occurred_at: format!("2026-01-15T14:00:0{round}Z"),
                    events: vec![
                        NewEvent::new(
                            EventId::parse(format!("evt_cas.r{round}w{writer}")).unwrap(),
                            "submission.filing",
                            json!({
                                "submission_id": "submission_cas_target",
                                "step_id": format!("step_r{round}w{writer}"),
                                "label": format!("CAS round {round} writer {writer}"),
                                "status": "active",
                            })
                            .to_string(),
                            format!("2026-01-15T14:00:0{round}Z"),
                        )
                        .unwrap(),
                    ],
                })
                .await
            }));
        }

        let mut round_winners = 0usize;
        let mut round_stale = 0usize;
        for task in round_tasks {
            match task.await.unwrap() {
                Ok(receipt) => {
                    assert_eq!(receipt.room_revision().get(), round + 1);
                    round_winners += 1;
                }
                Err(MutationError::StaleRevision { expected, actual }) => {
                    assert_eq!(expected.get(), round);
                    assert_eq!(actual.get(), round + 1);
                    round_stale += 1;
                }
                Err(other) => panic!("unexpected CAS error in round {round}: {other}"),
            }
        }
        assert_eq!(round_winners, 1);
        assert_eq!(round_stale, WRITERS - 1);
    }

    reader_stop.notify_one();
    let observed = reader_task.await.unwrap();
    assert!(!observed.is_empty());

    let collab_events = db.store.committed_events(&collab_room, 0).await.unwrap();
    assert_eq!(collab_events.len(), 4);
    assert_eq!(
        collab_events
            .iter()
            .map(|e| e.room_sequence())
            .collect::<Vec<_>>(),
        vec![1, 2, 3, 4]
    );
    assert_eq!(db.store.room_revision(&collab_room).await.unwrap().get(), 4);

    db.pool.close().await;
}

#[tokio::test]
async fn alternate_completion_orders_and_competing_rooms_preserve_determinism_and_causation() {
    let db = IsolatedRuntimeStore::create("competing-rooms").await;
    let room_orders: [(&str, [&str; 3], &str); 3] = [
        (
            "room_alpha",
            ["file_submission", "publish_dispatch", "publish_briefing"],
            "alpha",
        ),
        (
            "room_beta",
            ["publish_dispatch", "publish_briefing", "file_submission"],
            "beta",
        ),
        (
            "room_gamma",
            ["publish_briefing", "file_submission", "publish_dispatch"],
            "gamma",
        ),
    ];

    let barrier = Arc::new(Barrier::new(room_orders.len()));
    let mut handles = Vec::with_capacity(room_orders.len());

    for (room_id, order, tag) in room_orders {
        let store = db.store.clone();
        let start = Arc::clone(&barrier);
        let mut scenario = night_wire_scenario().expect("night wire scenario");
        scenario.plan.room_id = room_id.to_owned();
        scenario.scheduler = ScriptedScheduler::new(order);
        scenario.ids = ScriptedIdentifiers::new(
            [
                format!("res_{tag}_01"),
                format!("res_{tag}_02"),
                format!("res_{tag}_03"),
            ],
            [
                format!("evt_{tag}.0001"),
                format!("evt_{tag}.0002"),
                format!("evt_{tag}.0003"),
            ],
            [
                format!("{tag}-key:0001"),
                format!("{tag}-key:0002"),
                format!("{tag}-key:0003"),
            ],
        );
        handles.push(tokio::spawn(async move {
            start.wait().await;
            let run = SyntheticRuntime::new(
                store,
                scenario.clock,
                scenario.ids,
                scenario.scheduler,
                scenario.adapter,
            )
            .run(scenario.plan)
            .await
            .expect("competing room synthetic run succeeds");
            (room_id, order, tag, run)
        }));
    }

    let mut runs_by_room = BTreeMap::new();
    for handle in handles {
        let (room_id, order, tag, run) = handle.await.unwrap();
        assert_eq!(run.snapshot.room_id, room_id);
        assert_eq!(run.snapshot.revision, 3);
        assert_eq!(run.snapshot.watermark, 3);
        assert_eq!(
            run.events
                .iter()
                .map(|e| e.room_sequence)
                .collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        let expected_types: Vec<&str> = order
            .iter()
            .map(|job| match *job {
                "file_submission" => "submission.filing",
                "publish_dispatch" => "contribution.created",
                "publish_briefing" => "artifact.published",
                other => panic!("unexpected job {other}"),
            })
            .collect();
        assert_eq!(
            run.events
                .iter()
                .map(|e| e.event_type.as_str())
                .collect::<Vec<_>>(),
            expected_types
        );

        let durable = db
            .store
            .committed_events(&RoomId::parse(room_id).unwrap(), 0)
            .await
            .unwrap();
        assert_eq!(durable.len(), 3);
        assert!(durable.iter().all(|e| e.room_id().as_str() == room_id));
        assert!(durable.iter().all(|e| e.cause_kind() == "mutation"));
        assert!(
            durable
                .iter()
                .all(|e| e.actor_principal_id().map(PrincipalId::as_str)
                    == Some("prn_owner_human"))
        );
        runs_by_room.insert(room_id, (tag, run));
    }

    // Retrying `room_beta` with its original keys under a DIFFERENT completion order must
    // replay the exact original committed order without mutating room revision or events.
    let (_tag, original_beta) = runs_by_room.get("room_beta").unwrap();
    let mut beta_retry = night_wire_scenario().expect("beta retry scenario");
    beta_retry.plan.room_id = "room_beta".to_owned();
    // Original beta order was [publish_dispatch -> beta-key:0001, publish_briefing -> beta-key:0002, file_submission -> beta-key:0003].
    // Reschedule as [file_submission, publish_dispatch, publish_briefing] keeping each job's original idempotency key.
    beta_retry.scheduler =
        ScriptedScheduler::new(["file_submission", "publish_dispatch", "publish_briefing"]);
    beta_retry.ids = ScriptedIdentifiers::new(
        ["res_beta_retry1", "res_beta_retry2", "res_beta_retry3"],
        [
            "evt_beta_retry.0001",
            "evt_beta_retry.0002",
            "evt_beta_retry.0003",
        ],
        ["beta-key:0003", "beta-key:0001", "beta-key:0002"],
    );
    let replayed_beta = SyntheticRuntime::new(
        db.store.clone(),
        beta_retry.clock,
        beta_retry.ids,
        beta_retry.scheduler,
        beta_retry.adapter,
    )
    .run(beta_retry.plan)
    .await
    .expect("rescheduled replay returns original committed order");
    assert_eq!(&replayed_beta, original_beta);

    // Racing two conflicting SyntheticRuntime batches with the same keys in `room_collab`:
    // exactly one commits and the conflicting batch rolls back cleanly.
    let conflict_barrier = Arc::new(Barrier::new(2));
    let mut left_scenario = night_wire_scenario().unwrap();
    left_scenario.plan.room_id = "room_collab".to_owned();
    left_scenario.ids = ScriptedIdentifiers::new(
        ["res_left_01", "res_left_02", "res_left_03"],
        ["evt_left.0001", "evt_left.0002", "evt_left.0003"],
        ["synth-race:0001", "synth-race:0002", "synth-race:0003"],
    );

    let mut right_scenario = night_wire_scenario().unwrap();
    right_scenario.plan.room_id = "room_collab".to_owned();
    right_scenario.ids = ScriptedIdentifiers::new(
        ["res_right_01", "res_right_02", "res_right_03"],
        ["evt_right.0001", "evt_right.0002", "evt_right.0003"],
        ["synth-race:0001", "synth-race:0002", "synth-race:0003"],
    );
    right_scenario.adapter.replace_response(
        "file_submission",
        json!({
            "step_id": "step_conflict_001",
            "label": "Conflicting synthetic step",
            "status": "complete"
        }),
    );

    let s1 = db.store.clone();
    let s2 = db.store.clone();
    let cb1 = Arc::clone(&conflict_barrier);
    let cb2 = Arc::clone(&conflict_barrier);
    let t1 = tokio::spawn(async move {
        cb1.wait().await;
        SyntheticRuntime::new(
            s1,
            left_scenario.clock,
            left_scenario.ids,
            left_scenario.scheduler,
            left_scenario.adapter,
        )
        .run(left_scenario.plan)
        .await
    });
    let t2 = tokio::spawn(async move {
        cb2.wait().await;
        SyntheticRuntime::new(
            s2,
            right_scenario.clock,
            right_scenario.ids,
            right_scenario.scheduler,
            right_scenario.adapter,
        )
        .run(right_scenario.plan)
        .await
    });
    let r1 = t1.await.unwrap();
    let r2 = t2.await.unwrap();
    assert_eq!([&r1, &r2].iter().filter(|r| r.is_ok()).count(), 1);
    assert_eq!(
        [&r1, &r2]
            .iter()
            .filter(|r| matches!(
                r,
                Err(SyntheticError::Persistence(
                    MutationError::IdempotencyConflict
                ))
            ))
            .count(),
        1
    );
    let collab_room = RoomId::parse("room_collab").unwrap();
    assert_eq!(db.store.room_revision(&collab_room).await.unwrap().get(), 3);
    assert_eq!(
        db.store
            .committed_events(&collab_room, 0)
            .await
            .unwrap()
            .len(),
        3
    );

    // Scheduler also rejects duplicate/unplanned handoffs before writing anything.
    let mut bad_sched = night_wire_scenario().unwrap();
    bad_sched.plan = SyntheticPlan {
        room_id: "room_collab".to_owned(),
        actor_principal_id: "prn_owner_human".to_owned(),
        jobs: vec![
            SyntheticJob {
                key: "handoff_a".to_owned(),
                event_type: SyntheticEventType::ContributionCreated,
            },
            SyntheticJob {
                key: "handoff_a".to_owned(),
                event_type: SyntheticEventType::ContributionCreated,
            },
        ],
    };
    let sched_err = SyntheticRuntime::new(
        db.store.clone(),
        bad_sched.clock,
        bad_sched.ids,
        bad_sched.scheduler,
        bad_sched.adapter,
    )
    .run(bad_sched.plan)
    .await
    .expect_err("duplicate handoff job keys must be rejected before any write");
    assert!(sched_err.to_string().contains("duplicate job keys"));
    assert_eq!(db.store.room_revision(&collab_room).await.unwrap().get(), 3);

    db.pool.close().await;
}

#[tokio::test]
async fn bounded_handoffs_enforce_limit_reject_recursive_delegation_and_preserve_attribution() {
    const MAX_HANDOFFS: usize = 2;
    let db = IsolatedRuntimeStore::create("bounded-handoffs").await;

    let owner = domain_principal("prn_owner_human", PrincipalKind::Human, "Demo Owner");
    let wire_bot = domain_principal("prn_wire_bot", PrincipalKind::Bot, "Desk Wire");
    let risk_bot = domain_principal("prn_risk_bot", PrincipalKind::Bot, "Risk Desk");
    let synth_bot = domain_principal("prn_synth_bot", PrincipalKind::Bot, "Synthesis Desk");

    let room_id = RoomId::parse("room_collab").unwrap();
    let domain_room = Room::new(
        room_id.clone(),
        &owner,
        vec![
            owner.id().clone(),
            wire_bot.id().clone(),
            risk_bot.id().clone(),
            synth_bot.id().clone(),
        ],
    )
    .expect("construct domain collaboration room");

    // 1. Seed root human submission in `room_collab` (revision 0 -> 1).
    let root_submission = "sub_collab_001";
    db.store
        .create_resource(CreateResourceMutation {
            actor_principal_id: owner.id().clone(),
            operation: "collaboration.root".to_owned(),
            idempotency_key: IdempotencyKey::parse("collab-root:0001").unwrap(),
            request_fingerprint: RequestFingerprint::from_bytes(b"collab-root"),
            room_id: room_id.clone(),
            resource_id: ResourceId::parse(root_submission).unwrap(),
            expected_room_revision: Some(Revision::zero()),
            unmatchable_expected_room_revision: None,
            final_room_revision_json_pointer: None,
            state_json: json!({
                "kind": "root_submission",
                "submission_id": root_submission,
                "actor_principal_id": owner.id().as_str(),
            })
            .to_string(),
            occurred_at: "2026-01-15T15:00:00Z".to_owned(),
            events: vec![
                NewEvent::new(
                    EventId::parse("evt_collab.0001").unwrap(),
                    "submission.filing",
                    json!({
                        "submission_id": root_submission,
                        "step_id": "step_dispatch_001",
                        "label": "Dispatching to specialist bots",
                        "status": "active",
                    })
                    .to_string(),
                    "2026-01-15T15:00:00Z",
                )
                .unwrap(),
            ],
        })
        .await
        .expect("root submission commits");

    // 2. Depth-0 initial dispatch from owner -> Desk Wire (revision 1 -> 2).
    let rev_after_wire = commit_bounded_handoff(
        &db.store,
        &domain_room,
        MAX_HANDOFFS,
        HandoffRequest {
            room_id: "room_collab".to_owned(),
            contribution_id: "ctb_wire_001".to_owned(),
            event_id: "evt_collab.0002".to_owned(),
            idempotency_key: "handoff-d0:0001".to_owned(),
            from_actor: owner.id().to_string(),
            to_bot: wire_bot.clone(),
            to_handle: "@wire".to_owned(),
            root_submission_id: root_submission.to_owned(),
            parent_contribution_id: root_submission.to_owned(),
            prior_chain: vec![owner.id().to_string()],
            handoff_depth: 0,
            order: 1,
            expected_room_revision: Revision::new(1).unwrap(),
            title: "Desk Wire initial dispatch".to_owned(),
            summary: "Primary filing assessment handed off to risk desk.".to_owned(),
            occurred_at: "2026-01-15T15:00:05Z".to_owned(),
        },
    )
    .await
    .expect("depth-0 dispatch commits");
    assert_eq!(rev_after_wire.get(), 2);

    // 3. Depth-1 handoff from Desk Wire -> Risk Desk (revision 2 -> 3).
    let rev_after_risk = commit_bounded_handoff(
        &db.store,
        &domain_room,
        MAX_HANDOFFS,
        HandoffRequest {
            room_id: "room_collab".to_owned(),
            contribution_id: "ctb_risk_001".to_owned(),
            event_id: "evt_collab.0003".to_owned(),
            idempotency_key: "handoff-d1:0001".to_owned(),
            from_actor: wire_bot.id().to_string(),
            to_bot: risk_bot.clone(),
            to_handle: "@risk".to_owned(),
            root_submission_id: root_submission.to_owned(),
            parent_contribution_id: "ctb_wire_001".to_owned(),
            prior_chain: vec![owner.id().to_string(), wire_bot.id().to_string()],
            handoff_depth: 1,
            order: 2,
            expected_room_revision: rev_after_wire,
            title: "Risk Desk challenge".to_owned(),
            summary: "Challenges position weight against mandate cap.".to_owned(),
            occurred_at: "2026-01-15T15:00:10Z".to_owned(),
        },
    )
    .await
    .expect("depth-1 handoff commits");
    assert_eq!(rev_after_risk.get(), 3);

    // 4. Recursive delegation (Risk Desk -> Desk Wire, already in delegation chain)
    //    must be rejected even though depth 2 <= MAX_HANDOFFS.
    let recursive = commit_bounded_handoff(
        &db.store,
        &domain_room,
        MAX_HANDOFFS,
        HandoffRequest {
            room_id: "room_collab".to_owned(),
            contribution_id: "ctb_recursive_denied".to_owned(),
            event_id: "evt_collab.recursive".to_owned(),
            idempotency_key: "handoff-rec:0001".to_owned(),
            from_actor: risk_bot.id().to_string(),
            to_bot: wire_bot.clone(),
            to_handle: "@wire".to_owned(),
            root_submission_id: root_submission.to_owned(),
            parent_contribution_id: "ctb_risk_001".to_owned(),
            prior_chain: vec![
                owner.id().to_string(),
                wire_bot.id().to_string(),
                risk_bot.id().to_string(),
            ],
            handoff_depth: 2,
            order: 3,
            expected_room_revision: rev_after_risk,
            title: "Recursive bounce back".to_owned(),
            summary: "Must be rejected before persistence.".to_owned(),
            occurred_at: "2026-01-15T15:00:12Z".to_owned(),
        },
    )
    .await
    .expect_err("recursive delegation back to an earlier bot must be rejected");
    assert_eq!(
        recursive,
        HandoffRejection::RecursiveDelegation {
            target: wire_bot.id().to_string()
        }
    );
    assert_eq!(db.store.room_revision(&room_id).await.unwrap().get(), 3);

    // 5. Concurrent race for the FINAL allowed handoff slot (depth 2, revision 3 -> 4):
    //    two competing depth-2 handoffs race on expected_room_revision = 3;
    //    at most one may commit and the loser is fenced out by StaleRevision.
    let race_barrier = Arc::new(Barrier::new(2));
    let mut race_tasks = Vec::new();
    for (idx, summary) in [
        "Synthesis Desk final bounded handoff candidate A",
        "Synthesis Desk final bounded handoff candidate B",
    ]
    .into_iter()
    .enumerate()
    {
        let st = db.store.clone();
        let rm = domain_room.clone();
        let bot = synth_bot.clone();
        let start = Arc::clone(&race_barrier);
        let chain = vec![
            owner.id().to_string(),
            wire_bot.id().to_string(),
            risk_bot.id().to_string(),
        ];
        race_tasks.push(tokio::spawn(async move {
            start.wait().await;
            commit_bounded_handoff(
                &st,
                &rm,
                MAX_HANDOFFS,
                HandoffRequest {
                    room_id: "room_collab".to_owned(),
                    contribution_id: format!("ctb_synth_final_{idx}"),
                    event_id: format!("evt_collab.final{idx}"),
                    idempotency_key: format!("handoff-d2:000{idx}"),
                    from_actor: "prn_risk_bot".to_owned(),
                    to_bot: bot,
                    to_handle: "@synth".to_owned(),
                    root_submission_id: root_submission.to_owned(),
                    parent_contribution_id: "ctb_risk_001".to_owned(),
                    prior_chain: chain,
                    handoff_depth: 2,
                    order: 3,
                    expected_room_revision: rev_after_risk,
                    title: format!("Bounded synthesis {idx}"),
                    summary: summary.to_owned(),
                    occurred_at: "2026-01-15T15:00:15Z".to_owned(),
                },
            )
            .await
        }));
    }

    let mut slot_winners = Vec::new();
    let mut slot_stale = 0usize;
    for task in race_tasks {
        match task.await.unwrap() {
            Ok(rev) => slot_winners.push(rev),
            Err(HandoffRejection::StaleRevision {
                expected: 3,
                actual: 4,
            }) => slot_stale += 1,
            Err(other) => panic!("unexpected handoff slot race error: {other:?}"),
        }
    }
    assert_eq!(slot_winners, vec![Revision::new(4).unwrap()]);
    assert_eq!(slot_stale, 1);

    // 5b. In-bound handoff targeting a non-member bot is denied by authorization without writing.
    let unauthorized = commit_bounded_handoff(
        &db.store,
        &domain_room,
        MAX_HANDOFFS,
        HandoffRequest {
            room_id: "room_collab".to_owned(),
            contribution_id: "ctb_unauth_001".to_owned(),
            event_id: "evt_collab.unauth".to_owned(),
            idempotency_key: "handoff-unauth:0001".to_owned(),
            from_actor: wire_bot.id().to_string(),
            to_bot: domain_principal("prn_outsider_bot", PrincipalKind::Bot, "Outsider Desk"),
            to_handle: "@outsider".to_owned(),
            root_submission_id: root_submission.to_owned(),
            parent_contribution_id: "ctb_wire_001".to_owned(),
            prior_chain: vec![owner.id().to_string(), wire_bot.id().to_string()],
            handoff_depth: 1,
            order: 4,
            expected_room_revision: Revision::new(4).unwrap(),
            title: "Unauthorized handoff".to_owned(),
            summary: "Non-member bot must fail authorization.".to_owned(),
            occurred_at: "2026-01-15T15:00:18Z".to_owned(),
        },
    )
    .await
    .expect_err("non-member handoff target must be denied");
    assert!(matches!(unauthorized, HandoffRejection::Unauthorized(_)));
    assert_eq!(db.store.room_revision(&room_id).await.unwrap().get(), 4);

    // 6. Excessive handoff (depth 3 > MAX_HANDOFFS = 2) is rejected without writing.
    let excess = commit_bounded_handoff(
        &db.store,
        &domain_room,
        MAX_HANDOFFS,
        HandoffRequest {
            room_id: "room_collab".to_owned(),
            contribution_id: "ctb_excess_001".to_owned(),
            event_id: "evt_collab.excess".to_owned(),
            idempotency_key: "handoff-d3:0001".to_owned(),
            from_actor: synth_bot.id().to_string(),
            to_bot: domain_principal("prn_extra_bot", PrincipalKind::Bot, "Extra Desk"),
            to_handle: "@extra".to_owned(),
            root_submission_id: root_submission.to_owned(),
            parent_contribution_id: "ctb_synth_final_0".to_owned(),
            prior_chain: vec![
                owner.id().to_string(),
                wire_bot.id().to_string(),
                risk_bot.id().to_string(),
                synth_bot.id().to_string(),
            ],
            handoff_depth: 3,
            order: 4,
            expected_room_revision: Revision::new(4).unwrap(),
            title: "Excessive handoff".to_owned(),
            summary: "Exceeds configured handoff bound.".to_owned(),
            occurred_at: "2026-01-15T15:00:20Z".to_owned(),
        },
    )
    .await
    .expect_err("excessive handoff beyond max_handoffs must be rejected");
    assert_eq!(
        excess,
        HandoffRejection::MaxHandoffsExceeded {
            depth: 3,
            max_handoffs: MAX_HANDOFFS
        }
    );

    // 7. Verify durable transcript preserves exact attribution, causation, and bounded count.
    assert_eq!(db.store.room_revision(&room_id).await.unwrap().get(), 4);
    let events = db.store.committed_events(&room_id, 0).await.unwrap();
    assert_eq!(events.len(), 4);
    assert_eq!(
        events.iter().map(|e| e.room_sequence()).collect::<Vec<_>>(),
        vec![1, 2, 3, 4]
    );
    assert_eq!(
        events
            .iter()
            .map(|e| e.actor_principal_id().map(PrincipalId::as_str))
            .collect::<Vec<_>>(),
        vec![
            Some("prn_owner_human"),
            Some("prn_wire_bot"),
            Some("prn_risk_bot"),
            Some("prn_synth_bot"),
        ]
    );

    let resources = db
        .store
        .authorized_room_resources(&room_id, owner.id())
        .await
        .unwrap();
    assert_eq!(resources.len(), 4);
    let handoff_states: Vec<Value> = resources
        .iter()
        .map(|r| serde_json::from_str::<Value>(r.state_json()).unwrap())
        .filter(|v| v["kind"] == "handoff_contribution")
        .collect();
    assert_eq!(
        handoff_states.len(),
        3,
        "depth 0, depth 1, and bounded depth 2 only"
    );
    let depths: BTreeSet<u64> = handoff_states
        .iter()
        .map(|v| v["causation"]["handoff_depth"].as_u64().unwrap())
        .collect();
    assert_eq!(depths, BTreeSet::from([0, 1, 2]));
    for state in &handoff_states {
        assert_eq!(state["causation"]["root_submission_id"], root_submission);
        assert!(state["causation"]["handoff_depth"].as_u64().unwrap() <= MAX_HANDOFFS as u64);
    }

    db.pool.close().await;
}

#[tokio::test]
async fn cancellation_and_late_results_are_rejected_without_corrupting_transcript() {
    let db = IsolatedRuntimeStore::create("cancellation-late-results").await;
    let room_id = RoomId::parse("room_collab").unwrap();
    let owner_id = PrincipalId::parse("prn_owner_human").unwrap();
    let wire_bot_id = PrincipalId::parse("prn_wire_bot").unwrap();
    let risk_bot_id = PrincipalId::parse("prn_risk_bot").unwrap();
    let submission_id = ResourceId::parse("sub_cancel_001").unwrap();

    // 1. Seed active submission at revision 0 -> 1.
    db.store
        .create_resource(CreateResourceMutation {
            actor_principal_id: owner_id.clone(),
            operation: "turn.start".to_owned(),
            idempotency_key: IdempotencyKey::parse("cancel-turn:0001").unwrap(),
            request_fingerprint: RequestFingerprint::from_bytes(b"cancel-turn-start"),
            room_id: room_id.clone(),
            resource_id: submission_id.clone(),
            expected_room_revision: Some(Revision::zero()),
            unmatchable_expected_room_revision: None,
            final_room_revision_json_pointer: None,
            state_json: json!({"status": "active", "cancelled": false}).to_string(),
            occurred_at: "2026-01-15T16:00:00Z".to_owned(),
            events: vec![
                NewEvent::new(
                    EventId::parse("evt_cancel.0001").unwrap(),
                    "submission.filing",
                    json!({
                        "submission_id": "sub_cancel_001",
                        "step_id": "step_active_001",
                        "label": "Active work in flight",
                        "status": "active",
                    })
                    .to_string(),
                    "2026-01-15T16:00:00Z",
                )
                .unwrap(),
            ],
        })
        .await
        .expect("start active turn");
    let pre_cancel_rev = db.store.room_revision(&room_id).await.unwrap();
    assert_eq!(pre_cancel_rev.get(), 1);

    // 2. Spawn slow bot worker that captures pre-cancellation revision 1 and pauses.
    let worker_started = Arc::new(Notify::new());
    let release_late_worker = Arc::new(Notify::new());
    let worker_started_tx = Arc::clone(&worker_started);
    let release_late_rx = Arc::clone(&release_late_worker);
    let late_store = db.store.clone();
    let late_room = room_id.clone();
    let late_bot = wire_bot_id.clone();
    let late_worker = tokio::spawn(async move {
        worker_started_tx.notify_one();
        release_late_rx.notified().await;
        // Late single-resource result carrying pre-cancellation expected_room_revision = 1.
        late_store
            .create_resource(CreateResourceMutation {
                actor_principal_id: late_bot,
                operation: "turn.late_dispatch".to_owned(),
                idempotency_key: IdempotencyKey::parse("late-result:0001").unwrap(),
                request_fingerprint: RequestFingerprint::from_bytes(b"late-dispatch"),
                room_id: late_room,
                resource_id: ResourceId::parse("ctb_late_001").unwrap(),
                expected_room_revision: Some(pre_cancel_rev),
                unmatchable_expected_room_revision: None,
                final_room_revision_json_pointer: None,
                state_json: json!({"status": "late_should_not_commit"}).to_string(),
                occurred_at: "2026-01-15T16:00:05Z".to_owned(),
                events: vec![
                    NewEvent::new(
                        EventId::parse("evt_late.0001").unwrap(),
                        "contribution.created",
                        json!({
                            "contribution_id": "ctb_late_001",
                            "order": 1,
                            "author": {
                                "principal_id": "prn_wire_bot",
                                "kind": "bot",
                                "display_name": "Desk Wire",
                                "handle": "@wire",
                            },
                            "contribution_kind": "dispatch",
                            "title": "Late result after cancel",
                            "summary": "Must be rejected by revision fence.",
                            "status": "filed",
                            "stance": "neutral",
                        })
                        .to_string(),
                        "2026-01-15T16:00:05Z",
                    )
                    .unwrap(),
                ],
            })
            .await
    });

    worker_started.notified().await;

    // 3. Owner cancels the in-flight turn atomically (revision 1 -> 2).
    let cancel_receipt = db
        .store
        .update_resource(UpdateResourceMutation {
            actor_principal_id: owner_id.clone(),
            room_id: room_id.clone(),
            resource_id: submission_id.clone(),
            expected_room_revision: Some(pre_cancel_rev),
            final_room_revision_json_pointer: None,
            state_json: json!({
                "status": "cancelled",
                "cancelled": true,
                "cancelled_by": owner_id.as_str(),
            })
            .to_string(),
            occurred_at: "2026-01-15T16:00:02Z".to_owned(),
            events: vec![
                NewEvent::new(
                    EventId::parse("evt_cancel.0002").unwrap(),
                    "submission.filing",
                    json!({
                        "submission_id": "sub_cancel_001",
                        "step_id": "step_cancel_001",
                        "label": "Cancelled by room owner",
                        "status": "skipped",
                    })
                    .to_string(),
                    "2026-01-15T16:00:02Z",
                )
                .unwrap(),
            ],
        })
        .await
        .expect("cancellation update commits");
    assert_eq!(cancel_receipt.room_revision().get(), 2);

    // 4. Release the slow worker: its late result MUST fail with StaleRevision (1 vs 2).
    release_late_worker.notify_one();
    let late_err = late_worker
        .await
        .unwrap()
        .expect_err("late result after cancellation must be rejected");
    assert!(matches!(
        late_err,
        MutationError::StaleRevision { expected, actual }
            if expected.get() == 1 && actual.get() == 2
    ));

    // 5. A late multi-resource batch prepared before cancellation must roll back completely.
    let late_batch_err = db
        .store
        .create_resources_atomically(vec![
            CreateResourceMutation {
                actor_principal_id: wire_bot_id.clone(),
                operation: "turn.late_batch_a".to_owned(),
                idempotency_key: IdempotencyKey::parse("late-batch:0001").unwrap(),
                request_fingerprint: RequestFingerprint::from_bytes(b"late-batch-a"),
                room_id: room_id.clone(),
                resource_id: ResourceId::parse("ctb_late_batch_a").unwrap(),
                expected_room_revision: None,
                unmatchable_expected_room_revision: None,
                final_room_revision_json_pointer: None,
                state_json: json!({"late": "a"}).to_string(),
                occurred_at: "2026-01-15T16:00:06Z".to_owned(),
                events: vec![
                    NewEvent::new(
                        EventId::parse("evt_late_batch.0001").unwrap(),
                        "contribution.created",
                        json!({
                            "contribution_id": "ctb_late_batch_a",
                            "order": 1,
                            "author": {
                                "principal_id": "prn_wire_bot",
                                "kind": "bot",
                                "display_name": "Desk Wire",
                                "handle": "@wire",
                            },
                            "contribution_kind": "dispatch",
                            "title": "Late batch part A",
                            "summary": "Must roll back with part B.",
                            "status": "filed",
                            "stance": "neutral",
                        })
                        .to_string(),
                        "2026-01-15T16:00:06Z",
                    )
                    .unwrap(),
                ],
            },
            CreateResourceMutation {
                actor_principal_id: wire_bot_id.clone(),
                operation: "turn.late_batch_b".to_owned(),
                idempotency_key: IdempotencyKey::parse("late-batch:0002").unwrap(),
                request_fingerprint: RequestFingerprint::from_bytes(b"late-batch-b"),
                room_id: room_id.clone(),
                resource_id: ResourceId::parse("brief_late_batch_b").unwrap(),
                expected_room_revision: Some(pre_cancel_rev),
                unmatchable_expected_room_revision: None,
                final_room_revision_json_pointer: None,
                state_json: json!({"late": "b"}).to_string(),
                occurred_at: "2026-01-15T16:00:06Z".to_owned(),
                events: vec![
                    NewEvent::new(
                        EventId::parse("evt_late_batch.0002").unwrap(),
                        "artifact.published",
                        json!({
                            "artifact_id": "brief_late_batch_b",
                            "artifact_kind": "briefing",
                            "revision": 1,
                            "version": 1,
                            "status": "current",
                        })
                        .to_string(),
                        "2026-01-15T16:00:06Z",
                    )
                    .unwrap(),
                ],
            },
        ])
        .await
        .expect_err("late batch carrying stale pre-cancel revision must roll back");
    assert!(matches!(
        late_batch_err,
        MutationError::StaleRevision { expected, actual }
            if expected.get() == 1 && actual.get() == 3
    ));
    assert!(
        db.store
            .resource_state(&ResourceId::parse("ctb_late_batch_a").unwrap())
            .await
            .unwrap()
            .is_none(),
        "first item in rolled-back late batch must not persist"
    );

    // 6. Late result from a bot whose room membership was revoked mid-flight must fail closed.
    sqlx::query("DELETE FROM room_members WHERE room_id = ? AND principal_id = ?")
        .bind(room_id.as_str())
        .bind(risk_bot_id.as_str())
        .execute(&db.pool)
        .await
        .expect("revoke risk bot membership");

    let revoked_err = db
        .store
        .create_resource(CreateResourceMutation {
            actor_principal_id: risk_bot_id,
            operation: "turn.revoked_late".to_owned(),
            idempotency_key: IdempotencyKey::parse("revoked-late:0001").unwrap(),
            request_fingerprint: RequestFingerprint::from_bytes(b"revoked-late"),
            room_id: room_id.clone(),
            resource_id: ResourceId::parse("ctb_revoked_late").unwrap(),
            expected_room_revision: None,
            unmatchable_expected_room_revision: None,
            final_room_revision_json_pointer: None,
            state_json: json!({"status": "revoked"}).to_string(),
            occurred_at: "2026-01-15T16:00:07Z".to_owned(),
            events: vec![
                NewEvent::new(
                    EventId::parse("evt_revoked_late.0001").unwrap(),
                    "contribution.created",
                    json!({
                        "contribution_id": "ctb_revoked_late",
                        "order": 1,
                        "author": {
                            "principal_id": "prn_risk_bot",
                            "kind": "bot",
                            "display_name": "Risk Desk",
                            "handle": "@risk",
                        },
                        "contribution_kind": "dispatch",
                        "title": "Revoked bot late result",
                        "summary": "Must be denied after membership revocation.",
                        "status": "filed",
                        "stance": "challenges",
                    })
                    .to_string(),
                    "2026-01-15T16:00:07Z",
                )
                .unwrap(),
            ],
        })
        .await
        .expect_err("revoked bot late result must fail closed");
    assert!(matches!(revoked_err, MutationError::ActorNotRoomMember));

    // 7. Verify final durable transcript is intact, strictly attributed, and uncorrupted.
    assert_eq!(db.store.room_revision(&room_id).await.unwrap().get(), 2);
    let final_events = db.store.committed_events(&room_id, 0).await.unwrap();
    assert_eq!(final_events.len(), 2);
    assert_eq!(
        final_events
            .iter()
            .map(|e| (
                e.room_sequence(),
                e.event_id(),
                e.actor_principal_id().map(PrincipalId::as_str)
            ))
            .collect::<Vec<_>>(),
        vec![
            (1, "evt_cancel.0001", Some("prn_owner_human")),
            (2, "evt_cancel.0002", Some("prn_owner_human")),
        ]
    );
    let final_state = db
        .store
        .resource_state(&submission_id)
        .await
        .unwrap()
        .expect("cancelled submission state remains persisted");
    let final_json: Value = serde_json::from_str(final_state.state_json()).unwrap();
    assert_eq!(final_json["status"], "cancelled");
    assert_eq!(final_json["cancelled"], true);
    assert!(
        db.store
            .resource_state(&ResourceId::parse("ctb_late_001").unwrap())
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        db.store
            .resource_state(&ResourceId::parse("ctb_revoked_late").unwrap())
            .await
            .unwrap()
            .is_none()
    );

    db.pool.close().await;
}
