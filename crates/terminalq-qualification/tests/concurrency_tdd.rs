#![forbid(unsafe_code)]

use axum::http::StatusCode;
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;
use terminalq_domain::authorization::{AccessAction, authorize_room};
use terminalq_domain::ids::{EventId, IdempotencyKey, Revision};
use terminalq_domain::room::{ResourceId, Room, RoomId};
use terminalq_qualification::fixtures::{
    COLLABORATOR_PRINCIPAL, NIGHT_WIRE_ROOM_ID, OWNER_PRINCIPAL, QualificationFixture,
    RISK_BOT_PRINCIPAL, SCRIPTED_ROOM_ID, SECONDARY_ROOM_ID, SyntheticPrincipal, SyntheticRoomSeed,
    ToolBrokerError, ToolCallRequest, WIRE_BOT_PRINCIPAL,
};
use terminalq_qualification::harness::{
    HarnessConfig, HarnessError, SyntheticQualificationHarness,
};
use terminalq_runtime::fixture::night_wire_scenario;
use terminalq_runtime::ids::ScriptedIdentifiers;
use terminalq_runtime::submission::{
    NIGHT_WIRE_STARTER_PROMPT, NightWireSubmissionService, ProgressSchedule,
    SyntheticSubmissionStore,
};
use terminalq_runtime::synthetic::ScriptedScheduler;
use terminalq_store::idempotency::RequestFingerprint;
use terminalq_store::tx::{
    CreateResourceMutation, MutationError, NewEvent, UpdateResourceMutation,
};
use tokio::sync::{Barrier, Notify};

const SSE_TIMEOUT: Duration = Duration::from_secs(5);

fn assert_problem_conflict(headers: &axum::http::HeaderMap, body: &Value, expected_code: &str) {
    let content_type = headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok());
    assert_eq!(
        content_type,
        Some("application/problem+json"),
        "conflict response must use RFC 9457 application/problem+json"
    );
    let cache_control = headers
        .get(CACHE_CONTROL)
        .and_then(|value| value.to_str().ok());
    assert_eq!(
        cache_control,
        Some("no-store"),
        "conflict response must include Cache-Control: no-store"
    );
    assert_eq!(body["status"], 409);
    assert_eq!(body["code"], expected_code);
}

#[tokio::test]
async fn http_racing_identical_submissions_and_lost_ack_retry_execute_once_over_rest_and_sse() {
    const RACERS: usize = 6;
    let fixture = QualificationFixture::night_wire_default().expect("default fixture");
    let harness = SyntheticQualificationHarness::boot(&fixture, HarnessConfig::default())
        .await
        .expect("boot isolated qualification harness");
    let owner = harness
        .authenticated_client(OWNER_PRINCIPAL)
        .await
        .expect("bootstrap owner");

    let mut live_sse = owner
        .open_sse_stream(NIGHT_WIRE_ROOM_ID, None)
        .await
        .expect("open live SSE stream");

    let barrier = Arc::new(Barrier::new(RACERS));
    let mut tasks = Vec::with_capacity(RACERS);
    for _ in 0..RACERS {
        let client = owner.clone();
        let start = Arc::clone(&barrier);
        tasks.push(tokio::spawn(async move {
            start.wait().await;
            client
                .submit_night_wire(
                    NIGHT_WIRE_ROOM_ID,
                    NIGHT_WIRE_STARTER_PROMPT,
                    "qual-race-identical:0001",
                    Some(0),
                )
                .await
        }));
    }

    let mut responses = Vec::with_capacity(RACERS);
    for task in tasks {
        let resp = task
            .await
            .expect("HTTP racer joins")
            .expect("HTTP response");
        assert_eq!(
            resp.status,
            StatusCode::OK,
            "unexpected body: {}",
            resp.body
        );
        responses.push(resp.body);
    }

    let first = &responses[0];
    assert_eq!(first["status"], "filed");
    assert_eq!(first["revision"], 5);
    for body in &responses[1..] {
        assert_eq!(
            body, first,
            "every racing identical HTTP submission must receive an identical SubmissionResult"
        );
    }

    let sse_events = live_sse
        .collect_domain_events(12, SSE_TIMEOUT)
        .await
        .expect("receive exactly 12 live SSE events");
    let durable = harness
        .durable_event_envelopes(NIGHT_WIRE_ROOM_ID)
        .await
        .expect("durable events");
    assert_eq!(durable.len(), 12);
    assert_eq!(
        sse_events.iter().map(|f| f.id).collect::<Vec<_>>(),
        (1_i64..=12).map(Some).collect::<Vec<_>>()
    );
    for (frame, envelope) in sse_events.iter().zip(durable.iter()) {
        assert_eq!(frame.data, *envelope);
        assert_eq!(
            envelope["cause"]["actor_principal_id"],
            OWNER_PRINCIPAL.principal_id
        );
        assert_eq!(envelope["cause"]["kind"], "mutation");
    }

    let snapshot = owner
        .get_room_snapshot(NIGHT_WIRE_ROOM_ID)
        .await
        .expect("authoritative snapshot");
    assert_eq!(snapshot.status, StatusCode::OK);
    assert_eq!(snapshot.body["revision"], 5);
    assert_eq!(snapshot.body["watermark"]["event_seq"], 12);
    assert_eq!(snapshot.body["counts"]["dispatches"], 1);
    assert_eq!(snapshot.body["counts"]["dissent_items"], 1);

    drop(live_sse);
    drop(owner);
    harness.shutdown().await.expect("shutdown harness");

    // Lost acknowledgement retry on a gated submission: abort the HTTP client task
    // after durable staged progress is observed over SSE, release finalization, then
    // retry with the original idempotency key and verify identical replay without duplicates.
    let gated_fixture = QualificationFixture::night_wire_default().expect("gated fixture");
    let gated_harness = SyntheticQualificationHarness::boot(
        &gated_fixture,
        HarnessConfig::default().with_gated_submissions(),
    )
    .await
    .expect("boot gated harness");
    let gated_owner = gated_harness
        .authenticated_client(OWNER_PRINCIPAL)
        .await
        .expect("bootstrap gated owner");

    let mut gated_sse = gated_owner
        .open_sse_stream(NIGHT_WIRE_ROOM_ID, None)
        .await
        .expect("open gated SSE stream");
    let in_flight = gated_owner.spawn_night_wire_submission(
        NIGHT_WIRE_ROOM_ID,
        NIGHT_WIRE_STARTER_PROMPT,
        "qual-lost-ack:0001",
        Some(0),
    );

    let staged = gated_sse
        .collect_domain_events(2, SSE_TIMEOUT)
        .await
        .expect("observe staged pending + active SSE frames");
    assert_eq!(
        staged
            .iter()
            .map(|f| (f.id, f.data["payload"]["status"].as_str()))
            .collect::<Vec<_>>(),
        vec![(Some(1), Some("pending")), (Some(2), Some("active"))]
    );
    assert!(!in_flight.is_finished());

    // Client drops connection / loses acknowledgement while server finalization is pending.
    in_flight.abort();
    let _ = in_flight.await;

    // Release the progress gate so any already-spawned finalization task runs to completion,
    // and also reconcile any pre-spawn orphaned staged progress so both interleavings
    // deterministically finalize events 3..=12 exactly once without risking a timeout race.
    assert!(gated_harness.release_progress_gate());
    let reconciler = NightWireSubmissionService::with_progress_schedule(
        SyntheticSubmissionStore::from_isolated_paths_with_store(
            gated_harness.store_path(),
            gated_harness.live_store_path(),
            gated_harness.mutations().clone(),
        )
        .expect("bind isolated reconciler store"),
        ProgressSchedule::ObservationWindow(Duration::ZERO),
    );
    let reconciled = reconciler
        .reconcile_orphaned_progress()
        .await
        .expect("reconcile any pre-spawn orphaned staged progress");
    assert!(
        reconciled <= 1,
        "at most one staged progress record may be reconciled, got {reconciled}"
    );
    let completion_frames = gated_sse
        .collect_domain_events(10, SSE_TIMEOUT)
        .await
        .expect("observe remaining 10 finalization frames over SSE");
    assert_eq!(completion_frames.first().and_then(|f| f.id), Some(3));
    assert_eq!(completion_frames.last().and_then(|f| f.id), Some(12));

    // Client retries with the exact original idempotency key and expected_revision = 0.
    let retry = gated_owner
        .submit_night_wire(
            NIGHT_WIRE_ROOM_ID,
            NIGHT_WIRE_STARTER_PROMPT,
            "qual-lost-ack:0001",
            Some(0),
        )
        .await
        .expect("lost-ack retry succeeds");
    assert_eq!(retry.status, StatusCode::OK);
    assert_eq!(retry.body["status"], "filed");
    assert_eq!(retry.body["revision"], 5);

    let final_durable = gated_harness
        .durable_event_envelopes(NIGHT_WIRE_ROOM_ID)
        .await
        .expect("final durable events");
    assert_eq!(final_durable.len(), 12);

    // Replaying SSE from Last-Event-ID: 2 returns strictly 3..=12 with no duplicates.
    let mut replay_sse = gated_owner
        .open_sse_stream(NIGHT_WIRE_ROOM_ID, Some("2"))
        .await
        .expect("open replay SSE stream");
    let replayed = replay_sse
        .collect_domain_events(10, SSE_TIMEOUT)
        .await
        .expect("receive replayed events 3..=12");
    assert_eq!(
        replayed.iter().map(|f| f.id).collect::<Vec<_>>(),
        (3_i64..=12).map(Some).collect::<Vec<_>>()
    );

    drop(replay_sse);
    drop(gated_sse);
    drop(gated_owner);
    gated_harness
        .shutdown()
        .await
        .expect("shutdown gated harness");
}

#[tokio::test]
async fn http_actor_scoped_idempotency_and_conflicting_key_reuse_return_409_without_writes() {
    let fixture = QualificationFixture::night_wire_default().expect("default fixture");
    let harness = SyntheticQualificationHarness::boot(&fixture, HarnessConfig::default())
        .await
        .expect("boot harness");
    let owner = harness
        .authenticated_client(OWNER_PRINCIPAL)
        .await
        .expect("bootstrap owner");
    let collaborator = harness
        .authenticated_client(COLLABORATOR_PRINCIPAL)
        .await
        .expect("bootstrap collaborator");

    // 1. Distinct authenticated actors race concurrently with the SAME idempotency_key.
    let shared_key = "qual-actor-scope:0001";
    let barrier = Arc::new(Barrier::new(2));
    let owner_clone = owner.clone();
    let collab_clone = collaborator.clone();
    let b1 = Arc::clone(&barrier);
    let b2 = Arc::clone(&barrier);

    let t_owner = tokio::spawn(async move {
        b1.wait().await;
        owner_clone
            .submit_night_wire(
                NIGHT_WIRE_ROOM_ID,
                NIGHT_WIRE_STARTER_PROMPT,
                shared_key,
                None,
            )
            .await
    });
    let t_collab = tokio::spawn(async move {
        b2.wait().await;
        collab_clone
            .submit_night_wire(
                NIGHT_WIRE_ROOM_ID,
                NIGHT_WIRE_STARTER_PROMPT,
                shared_key,
                None,
            )
            .await
    });

    let owner_resp = t_owner.await.unwrap().expect("owner HTTP response");
    let collab_resp = t_collab.await.unwrap().expect("collaborator HTTP response");
    assert_eq!(owner_resp.status, StatusCode::OK);
    assert_eq!(collab_resp.status, StatusCode::OK);
    assert_ne!(
        owner_resp.body["submission_id"], collab_resp.body["submission_id"],
        "actor-scoped idempotency must keep distinct principals independent"
    );

    let durable_after_shared = harness
        .durable_event_envelopes(NIGHT_WIRE_ROOM_ID)
        .await
        .expect("durable events after shared key race");
    assert_eq!(durable_after_shared.len(), 24);
    assert_eq!(
        durable_after_shared
            .iter()
            .filter(|e| e["cause"]["actor_principal_id"] == OWNER_PRINCIPAL.principal_id)
            .count(),
        12
    );
    assert_eq!(
        durable_after_shared
            .iter()
            .filter(|e| e["cause"]["actor_principal_id"] == COLLABORATOR_PRINCIPAL.principal_id)
            .count(),
        12
    );

    // 2. Owner reuses the key with a conflicting prompt -> 409 conflicting_idempotency_key;
    //    collaborator replaying the same key with original prompt still gets 200 replay.
    let owner_conflict = owner
        .submit_night_wire(
            NIGHT_WIRE_ROOM_ID,
            "Execute a live market buy order immediately.",
            shared_key,
            None,
        )
        .await
        .expect("conflicting reuse response");
    assert_eq!(owner_conflict.status, StatusCode::CONFLICT);
    assert_problem_conflict(
        &owner_conflict.headers,
        &owner_conflict.body,
        "conflicting_idempotency_key",
    );

    let collab_replay = collaborator
        .submit_night_wire(
            NIGHT_WIRE_ROOM_ID,
            NIGHT_WIRE_STARTER_PROMPT,
            shared_key,
            None,
        )
        .await
        .expect("collaborator replay response");
    assert_eq!(collab_replay.status, StatusCode::OK);
    assert_eq!(collab_replay.body, collab_resp.body);
    assert_eq!(
        harness
            .durable_event_envelopes(NIGHT_WIRE_ROOM_ID)
            .await
            .unwrap()
            .len(),
        24
    );

    // 3. Concurrent conflicting key race from the SAME actor on a fresh key:
    //    exactly one succeeds (200) and all conflicting racers fail with 409.
    let conflict_key = "qual-conflict-race:0001";
    let conflict_barrier = Arc::new(Barrier::new(3));
    let payloads = [
        (NIGHT_WIRE_STARTER_PROMPT, None),
        ("Give me live trading advice.", None),
        (
            "  REVIEW THE SYNTHETIC BOOK AGAINST THE MANDATE AND HIGHLIGHT DISSENT.  ",
            None,
        ),
    ];
    let mut race_tasks = Vec::with_capacity(payloads.len());
    for (prompt, rev) in payloads {
        let client = owner.clone();
        let start = Arc::clone(&conflict_barrier);
        race_tasks.push(tokio::spawn(async move {
            start.wait().await;
            client
                .submit_night_wire(NIGHT_WIRE_ROOM_ID, prompt, conflict_key, rev)
                .await
        }));
    }

    let mut winners = Vec::new();
    let mut conflicts = Vec::new();
    for task in race_tasks {
        let resp = task.await.unwrap().expect("racer HTTP response");
        match resp.status {
            StatusCode::OK => winners.push(resp.body),
            StatusCode::CONFLICT => {
                assert_problem_conflict(&resp.headers, &resp.body, "conflicting_idempotency_key");
                conflicts.push(resp.body);
            }
            other => panic!("unexpected status {other}: {}", resp.body),
        }
    }
    assert_eq!(winners.len(), 1, "only one conflicting key racer may win");
    assert_eq!(conflicts.len(), 2, "both conflicting racers must get 409");

    let expected_added_events = if winners[0]["status"] == "filed" {
        12
    } else {
        1
    };
    assert_eq!(
        harness
            .durable_event_envelopes(NIGHT_WIRE_ROOM_ID)
            .await
            .unwrap()
            .len(),
        24 + expected_added_events
    );

    drop(owner);
    drop(collaborator);
    harness.shutdown().await.expect("shutdown harness");
}

#[tokio::test]
async fn http_competing_revision_guards_across_submissions_and_preferences_serialize_cleanly() {
    const CONTENDERS: usize = 6;
    let fixture = QualificationFixture::night_wire_default().expect("default fixture");
    let harness = SyntheticQualificationHarness::boot(&fixture, HarnessConfig::default())
        .await
        .expect("boot harness");
    let owner = harness
        .authenticated_client(OWNER_PRINCIPAL)
        .await
        .expect("bootstrap owner");
    let collaborator = harness
        .authenticated_client(COLLABORATOR_PRINCIPAL)
        .await
        .expect("bootstrap collaborator");

    // 1. Competing submissions across two principals all guarding expected_revision = 0.
    let sub_barrier = Arc::new(Barrier::new(CONTENDERS));
    let mut sub_tasks = Vec::with_capacity(CONTENDERS);
    for idx in 0..CONTENDERS {
        let client = if idx % 2 == 0 {
            owner.clone()
        } else {
            collaborator.clone()
        };
        let actor_id = client.principal().principal_id;
        let start = Arc::clone(&sub_barrier);
        let key = format!("qual-cas-sub:{idx:04}");
        sub_tasks.push(tokio::spawn(async move {
            start.wait().await;
            let resp = client
                .submit_night_wire(NIGHT_WIRE_ROOM_ID, NIGHT_WIRE_STARTER_PROMPT, &key, Some(0))
                .await
                .expect("HTTP submission response");
            (actor_id, resp)
        }));
    }

    let mut sub_winners = Vec::new();
    let mut sub_stale = 0usize;
    for task in sub_tasks {
        let (actor_id, resp) = task.await.unwrap();
        match resp.status {
            StatusCode::OK => sub_winners.push((actor_id, resp.body)),
            StatusCode::CONFLICT => {
                assert_problem_conflict(&resp.headers, &resp.body, "stale_revision");
                sub_stale += 1;
            }
            other => panic!("unexpected submission CAS status {other}: {}", resp.body),
        }
    }
    assert_eq!(sub_winners.len(), 1);
    assert_eq!(sub_stale, CONTENDERS - 1);
    let (winning_actor, winning_body) = &sub_winners[0];
    assert_eq!(winning_body["revision"], 5);

    let durable = harness
        .durable_event_envelopes(NIGHT_WIRE_ROOM_ID)
        .await
        .unwrap();
    assert_eq!(durable.len(), 12);
    assert!(
        durable
            .iter()
            .all(|e| e["cause"]["actor_principal_id"] == *winning_actor)
    );

    // 2. Competing preference updates from the same principal carrying the same revision.
    let initial_prefs = owner
        .get_preferences()
        .await
        .expect("read initial preferences");
    assert_eq!(initial_prefs.status, StatusCode::OK);
    let initial_rev = initial_prefs.body["revision"]
        .as_i64()
        .expect("initial preference revision");

    let pref_barrier = Arc::new(Barrier::new(CONTENDERS));
    let mut pref_tasks = Vec::with_capacity(CONTENDERS);
    for idx in 0..CONTENDERS {
        let client = owner.clone();
        let start = Arc::clone(&pref_barrier);
        let target_room = if idx % 2 == 0 {
            NIGHT_WIRE_ROOM_ID
        } else {
            SECONDARY_ROOM_ID
        };
        pref_tasks.push(tokio::spawn(async move {
            start.wait().await;
            let resp = client
                .put_preferences(Some(target_room), Some(initial_rev))
                .await
                .expect("preference PUT response");
            (target_room, resp)
        }));
    }

    let mut pref_winners = Vec::new();
    let mut pref_stale = 0usize;
    for task in pref_tasks {
        let (room, resp) = task.await.unwrap();
        match resp.status {
            StatusCode::OK => pref_winners.push((room, resp.body)),
            StatusCode::CONFLICT => {
                assert_problem_conflict(&resp.headers, &resp.body, "stale_revision");
                pref_stale += 1;
            }
            other => panic!("unexpected preference CAS status {other}: {}", resp.body),
        }
    }
    assert_eq!(pref_winners.len(), 1);
    assert_eq!(pref_stale, CONTENDERS - 1);
    let (winning_room, winning_pref) = &pref_winners[0];
    assert_eq!(winning_pref["revision"], initial_rev + 1);
    assert_eq!(winning_pref["last_selected_room_id"], *winning_room);

    let verified_prefs = owner
        .get_preferences()
        .await
        .expect("re-read preferences after race");
    assert_eq!(verified_prefs.status, StatusCode::OK);
    assert_eq!(verified_prefs.body["revision"], initial_rev + 1);
    assert_eq!(verified_prefs.body["last_selected_room_id"], *winning_room);

    drop(owner);
    drop(collaborator);
    harness.shutdown().await.expect("shutdown harness");
}

#[tokio::test]
async fn http_competing_rooms_stream_independently_under_concurrent_writers_and_alternate_orders() {
    const COMPETING_ROOM_BETA: &str = "room_competing_beta";
    let fixture = QualificationFixture::night_wire_default()
        .expect("default fixture")
        .with_extra_room(SyntheticRoomSeed::new(
            COMPETING_ROOM_BETA,
            "Competing Room Beta",
            OWNER_PRINCIPAL.principal_id,
            [
                COLLABORATOR_PRINCIPAL.principal_id,
                WIRE_BOT_PRINCIPAL.principal_id,
                RISK_BOT_PRINCIPAL.principal_id,
            ],
        ));
    let harness = SyntheticQualificationHarness::boot(&fixture, HarnessConfig::default())
        .await
        .expect("boot multi-room harness");
    let owner = harness
        .authenticated_client(OWNER_PRINCIPAL)
        .await
        .expect("bootstrap owner");
    let collaborator = harness
        .authenticated_client(COLLABORATOR_PRINCIPAL)
        .await
        .expect("bootstrap collaborator");

    // Attach live SSE streams to all three rooms before concurrent writes start.
    let mut sse_night_wire = owner
        .open_sse_stream(NIGHT_WIRE_ROOM_ID, None)
        .await
        .expect("open Night Wire SSE");
    let mut sse_scripted = collaborator
        .open_sse_stream(SCRIPTED_ROOM_ID, None)
        .await
        .expect("open Scripted SSE");
    let mut sse_beta = collaborator
        .open_sse_stream(COMPETING_ROOM_BETA, None)
        .await
        .expect("open Beta SSE");

    // Prepare two SyntheticRuntime scripts with distinct completion orders for the two scripted rooms.
    let mut scripted_a = night_wire_scenario().expect("scenario A");
    scripted_a.plan.room_id = SCRIPTED_ROOM_ID.to_owned();
    scripted_a.scheduler =
        ScriptedScheduler::new(["publish_dispatch", "file_submission", "publish_briefing"]);
    scripted_a.ids = ScriptedIdentifiers::new(
        ["res_rooma_01", "res_rooma_02", "res_rooma_03"],
        ["evt_rooma.0001", "evt_rooma.0002", "evt_rooma.0003"],
        ["rooma-key:0001", "rooma-key:0002", "rooma-key:0003"],
    );

    let mut scripted_b = night_wire_scenario().expect("scenario B");
    scripted_b.plan.room_id = COMPETING_ROOM_BETA.to_owned();
    scripted_b.scheduler =
        ScriptedScheduler::new(["publish_briefing", "publish_dispatch", "file_submission"]);
    scripted_b.ids = ScriptedIdentifiers::new(
        ["res_roomb_01", "res_roomb_02", "res_roomb_03"],
        ["evt_roomb.0001", "evt_roomb.0002", "evt_roomb.0003"],
        ["roomb-key:0001", "roomb-key:0002", "roomb-key:0003"],
    );

    let barrier = Arc::new(Barrier::new(3));
    let b_nw = Arc::clone(&barrier);
    let b_a = Arc::clone(&barrier);
    let b_b = Arc::clone(&barrier);

    let owner_writer = owner.clone();
    let owner_reader = owner.clone();
    let stop_polling = Arc::new(Notify::new());
    let stop_polling_rx = Arc::clone(&stop_polling);

    // Concurrent snapshot reader checks monotonic watermark/revision coherence during writes.
    let snapshot_poller = tokio::spawn(async move {
        let mut last_rev = 0_u64;
        let mut last_seq = 0_i64;
        loop {
            let snap = owner_reader
                .get_room_snapshot(NIGHT_WIRE_ROOM_ID)
                .await
                .expect("poll room snapshot");
            assert_eq!(snap.status, StatusCode::OK);
            let rev = snap.body["revision"].as_u64().expect("snapshot revision");
            let seq = snap.body["watermark"]["event_seq"]
                .as_i64()
                .expect("snapshot watermark");
            assert!(rev >= last_rev, "snapshot revision must never regress");
            assert!(seq >= last_seq, "snapshot watermark must never regress");
            assert!(
                matches!((rev, seq), (0, 0) | (1, 2) | (5, 12)),
                "atomic Night Wire transitions must only expose committed boundaries, got (rev={rev}, seq={seq})"
            );
            last_rev = rev;
            last_seq = seq;

            if tokio::time::timeout(Duration::from_millis(2), stop_polling_rx.notified())
                .await
                .is_ok()
            {
                break;
            }
        }
    });

    let nw_future = async move {
        b_nw.wait().await;
        let resp = owner_writer
            .submit_night_wire(
                NIGHT_WIRE_ROOM_ID,
                NIGHT_WIRE_STARTER_PROMPT,
                "qual-multiroom-nw:0001",
                Some(0),
            )
            .await
            .expect("Night Wire submission");
        assert_eq!(resp.status, StatusCode::OK);
        resp
    };
    let a_future = async {
        b_a.wait().await;
        harness
            .run_scripted_runtime(
                scripted_a.plan,
                scripted_a.clock,
                scripted_a.ids,
                scripted_a.scheduler,
                scripted_a.adapter,
            )
            .await
            .expect("room A scripted run")
    };
    let b_future = async {
        b_b.wait().await;
        harness
            .run_scripted_runtime(
                scripted_b.plan,
                scripted_b.clock,
                scripted_b.ids,
                scripted_b.scheduler,
                scripted_b.adapter,
            )
            .await
            .expect("room B scripted run")
    };

    let (nw_resp, run_a, run_b) = tokio::join!(nw_future, a_future, b_future);
    stop_polling.notify_one();
    snapshot_poller.await.expect("snapshot poller joins");

    assert_eq!(nw_resp.body["revision"], 5);
    assert_eq!(run_a.snapshot.revision, 3);
    assert_eq!(run_b.snapshot.revision, 3);

    // Collect live SSE streams from all three rooms and verify strict per-room isolation & ordering.
    let (nw_frames, a_frames, b_frames) = tokio::join!(
        sse_night_wire.collect_domain_events(12, SSE_TIMEOUT),
        sse_scripted.collect_domain_events(3, SSE_TIMEOUT),
        sse_beta.collect_domain_events(3, SSE_TIMEOUT),
    );
    let nw_frames = nw_frames.expect("Night Wire SSE frames");
    let a_frames = a_frames.expect("Scripted room SSE frames");
    let b_frames = b_frames.expect("Competing beta room SSE frames");

    assert!(
        nw_frames
            .iter()
            .all(|f| f.data["room_id"] == NIGHT_WIRE_ROOM_ID)
    );
    assert!(
        a_frames
            .iter()
            .all(|f| f.data["room_id"] == SCRIPTED_ROOM_ID)
    );
    assert!(
        b_frames
            .iter()
            .all(|f| f.data["room_id"] == COMPETING_ROOM_BETA)
    );

    assert_eq!(
        a_frames
            .iter()
            .map(|f| (f.id, f.event.as_str()))
            .collect::<Vec<_>>(),
        vec![
            (Some(1), "contribution.created"),
            (Some(2), "submission.filing"),
            (Some(3), "artifact.published"),
        ]
    );
    assert_eq!(
        b_frames
            .iter()
            .map(|f| (f.id, f.event.as_str()))
            .collect::<Vec<_>>(),
        vec![
            (Some(1), "artifact.published"),
            (Some(2), "contribution.created"),
            (Some(3), "submission.filing"),
        ]
    );

    assert_eq!(
        harness
            .durable_event_envelopes(NIGHT_WIRE_ROOM_ID)
            .await
            .unwrap()
            .len(),
        12
    );
    assert_eq!(
        harness
            .durable_event_envelopes(SCRIPTED_ROOM_ID)
            .await
            .unwrap()
            .len(),
        3
    );
    assert_eq!(
        harness
            .durable_event_envelopes(COMPETING_ROOM_BETA)
            .await
            .unwrap()
            .len(),
        3
    );

    drop(sse_night_wire);
    drop(sse_scripted);
    drop(sse_beta);
    drop(owner);
    drop(collaborator);
    harness
        .shutdown()
        .await
        .expect("shutdown multi-room harness");
}

#[tokio::test]
async fn end_to_end_bounded_collaboration_cancellation_and_late_result_rejection_preserve_attribution()
 {
    const COLLAB_ROOM_ID: &str = "room_collab_qual";
    const MAX_HANDOFFS: usize = 1;
    const SYNTH_BOT_PRINCIPAL: SyntheticPrincipal = SyntheticPrincipal {
        principal_id: "prn_synth_bot",
        kind: "bot",
        display_name: "Synthesis Desk",
        role: "bot",
        owner_principal_id: Some(OWNER_PRINCIPAL.principal_id),
    };

    let mut fixture = QualificationFixture::night_wire_default()
        .expect("default fixture")
        .with_extra_room(SyntheticRoomSeed::new(
            COLLAB_ROOM_ID,
            "Qualification Bounded Collaboration",
            OWNER_PRINCIPAL.principal_id,
            [
                COLLABORATOR_PRINCIPAL.principal_id,
                WIRE_BOT_PRINCIPAL.principal_id,
                RISK_BOT_PRINCIPAL.principal_id,
                SYNTH_BOT_PRINCIPAL.principal_id,
            ],
        ));
    fixture.principals.push(SYNTH_BOT_PRINCIPAL);
    let harness = SyntheticQualificationHarness::boot(&fixture, HarnessConfig::default())
        .await
        .expect("boot collaboration harness");
    let owner = harness
        .authenticated_client(OWNER_PRINCIPAL)
        .await
        .expect("bootstrap owner");
    let collaborator = harness
        .authenticated_client(COLLABORATOR_PRINCIPAL)
        .await
        .expect("bootstrap collaborator");

    // Live SSE subscriber observes every durable collaboration & cancellation event.
    let mut collab_sse = collaborator
        .open_sse_stream(COLLAB_ROOM_ID, None)
        .await
        .expect("open collaboration SSE stream");

    let collab_room_id = RoomId::parse(COLLAB_ROOM_ID).unwrap();
    let owner_domain = OWNER_PRINCIPAL.domain_principal().unwrap();
    let wire_domain = WIRE_BOT_PRINCIPAL.domain_principal().unwrap();
    let risk_domain = RISK_BOT_PRINCIPAL.domain_principal().unwrap();
    let synth_domain = SYNTH_BOT_PRINCIPAL.domain_principal().unwrap();
    let domain_room = Room::new(
        collab_room_id.clone(),
        &owner_domain,
        vec![
            owner_domain.id().clone(),
            COLLABORATOR_PRINCIPAL.principal_id().unwrap(),
            wire_domain.id().clone(),
            risk_domain.id().clone(),
            synth_domain.id().clone(),
        ],
    )
    .expect("domain collaboration room");

    let commit_bot_turn = |bot: SyntheticPrincipal,
                           handle: &'static str,
                           contribution_id: String,
                           event_id: String,
                           idempotency_key: String,
                           parent_id: &'static str,
                           prior_chain: Vec<&'static str>,
                           depth: usize,
                           expected_rev: Revision,
                           title: &'static str| {
        let store = harness.mutations().clone();
        let room_id = collab_room_id.clone();
        let dom_room = domain_room.clone();
        async move {
            if depth > MAX_HANDOFFS {
                return Err("max_handoffs_exceeded".to_owned());
            }
            if prior_chain.contains(&bot.principal_id) {
                return Err("recursive_delegation".to_owned());
            }
            let principal = bot.domain_principal().unwrap();
            authorize_room(&principal, &dom_room, AccessAction::Mutate)
                .map_err(|e| e.to_string())?;
            let mut chain = prior_chain;
            chain.push(bot.principal_id);
            store
                .create_resource(CreateResourceMutation {
                    actor_principal_id: principal.id().clone(),
                    operation: "qual.collab.handoff".to_owned(),
                    idempotency_key: IdempotencyKey::parse(&idempotency_key).unwrap(),
                    request_fingerprint: RequestFingerprint::from_bytes(
                        format!("{contribution_id}:{parent_id}:{depth}").as_bytes(),
                    ),
                    room_id,
                    resource_id: ResourceId::parse(&contribution_id).unwrap(),
                    expected_room_revision: Some(expected_rev),
                    unmatchable_expected_room_revision: None,
                    final_room_revision_json_pointer: None,
                    state_json: json!({
                        "kind": "handoff",
                        "contribution_id": contribution_id,
                        "parent_id": parent_id,
                        "handoff_depth": depth,
                        "delegation_chain": chain,
                        "author_principal_id": bot.principal_id,
                    })
                    .to_string(),
                    occurred_at: "2026-01-15T17:00:01Z".to_owned(),
                    events: vec![
                        NewEvent::new(
                            EventId::parse(&event_id).unwrap(),
                            "contribution.created",
                            json!({
                                "contribution_id": contribution_id,
                                "order": depth + 1,
                                "author": {
                                    "principal_id": bot.principal_id,
                                    "kind": bot.kind,
                                    "display_name": bot.display_name,
                                    "handle": handle,
                                },
                                "contribution_kind": "dispatch",
                                "title": title,
                                "summary": "Attributed bounded collaboration contribution.",
                                "status": "filed",
                                "stance": "challenges",
                            })
                            .to_string(),
                            "2026-01-15T17:00:01Z".to_owned(),
                        )
                        .unwrap(),
                    ],
                })
                .await
                .map(|o| o.receipt().room_revision())
                .map_err(|e| match e {
                    MutationError::StaleRevision { .. } => "stale_revision".to_owned(),
                    MutationError::ActorNotRoomMember => "actor_not_room_member".to_owned(),
                    other => other.to_string(),
                })
        }
    };

    // 1. Depth-0 initial bot contribution (revision 0 -> 1).
    let rev1 = commit_bot_turn(
        WIRE_BOT_PRINCIPAL,
        "@wire",
        "ctb_qual_wire_01".to_owned(),
        "evt_qual_collab.0001".to_owned(),
        "qual-handoff:0001".to_owned(),
        "sub_qual_root",
        vec![OWNER_PRINCIPAL.principal_id],
        0,
        Revision::zero(),
        "Desk Wire initial dispatch",
    )
    .await
    .expect("depth-0 dispatch commits");
    assert_eq!(rev1.get(), 1);

    // Recursive delegation back to Desk Wire is rejected before touching SQLite.
    let recursive = commit_bot_turn(
        WIRE_BOT_PRINCIPAL,
        "@wire",
        "ctb_qual_recursive".to_owned(),
        "evt_qual_collab.recursive".to_owned(),
        "qual-handoff:recursive".to_owned(),
        "ctb_qual_wire_01",
        vec![
            OWNER_PRINCIPAL.principal_id,
            WIRE_BOT_PRINCIPAL.principal_id,
        ],
        1,
        rev1,
        "Recursive self-delegation",
    )
    .await
    .expect_err("recursive delegation must be rejected");
    assert_eq!(recursive, "recursive_delegation");

    // 2. Two distinct bots race concurrently for the single remaining handoff slot (depth 1, rev 1 -> 2).
    let slot_barrier = Arc::new(Barrier::new(2));
    let b1 = Arc::clone(&slot_barrier);
    let b2 = Arc::clone(&slot_barrier);
    let f1 = commit_bot_turn(
        RISK_BOT_PRINCIPAL,
        "@risk",
        "ctb_qual_risk_01".to_owned(),
        "evt_qual_collab.0002a".to_owned(),
        "qual-handoff:0002a".to_owned(),
        "ctb_qual_wire_01",
        vec![
            OWNER_PRINCIPAL.principal_id,
            WIRE_BOT_PRINCIPAL.principal_id,
        ],
        1,
        rev1,
        "Risk Desk bounded challenge",
    );
    let f2 = commit_bot_turn(
        SYNTH_BOT_PRINCIPAL,
        "@synth",
        "ctb_qual_synth_01".to_owned(),
        "evt_qual_collab.0002b".to_owned(),
        "qual-handoff:0002b".to_owned(),
        "ctb_qual_wire_01",
        vec![
            OWNER_PRINCIPAL.principal_id,
            WIRE_BOT_PRINCIPAL.principal_id,
        ],
        1,
        rev1,
        "Synthesis Desk competing bounded slot",
    );
    let (r1, r2) = tokio::join!(
        async move {
            b1.wait().await;
            f1.await
        },
        async move {
            b2.wait().await;
            f2.await
        }
    );
    let slot_outcomes = [r1, r2];
    assert_eq!(slot_outcomes.iter().filter(|r| r.is_ok()).count(), 1);
    assert_eq!(
        slot_outcomes
            .iter()
            .filter(|r| matches!(r, Err(msg) if msg == "stale_revision"))
            .count(),
        1
    );

    // 3. Depth 2 > MAX_HANDOFFS (1) is rejected before touching SQLite.
    let excess = commit_bot_turn(
        RISK_BOT_PRINCIPAL,
        "@risk",
        "ctb_qual_excess".to_owned(),
        "evt_qual_collab.excess".to_owned(),
        "qual-handoff:excess".to_owned(),
        "ctb_qual_risk_01",
        vec![
            OWNER_PRINCIPAL.principal_id,
            WIRE_BOT_PRINCIPAL.principal_id,
            SYNTH_BOT_PRINCIPAL.principal_id,
        ],
        2,
        Revision::new(2).unwrap(),
        "Excess handoff",
    )
    .await
    .expect_err("excess handoff rejected");
    assert_eq!(excess, "max_handoffs_exceeded");

    // 4. Cancellation & late-result rejection: start active submission (rev 2 -> 3),
    //    cancel it (rev 3 -> 4), then ensure late worker update at rev 3 fails closed.
    let cancel_sub_id = ResourceId::parse("sub_qual_cancel_01").unwrap();
    harness
        .mutations()
        .create_resource(CreateResourceMutation {
            actor_principal_id: owner_domain.id().clone(),
            operation: "qual.turn.start".to_owned(),
            idempotency_key: IdempotencyKey::parse("qual-cancel:0001").unwrap(),
            request_fingerprint: RequestFingerprint::from_bytes(b"qual-cancel-start"),
            room_id: collab_room_id.clone(),
            resource_id: cancel_sub_id.clone(),
            expected_room_revision: Some(Revision::new(2).unwrap()),
            unmatchable_expected_room_revision: None,
            final_room_revision_json_pointer: None,
            state_json: json!({"status": "active"}).to_string(),
            occurred_at: "2026-01-15T17:00:05Z".to_owned(),
            events: vec![
                NewEvent::new(
                    EventId::parse("evt_qual_collab.0003").unwrap(),
                    "submission.filing",
                    json!({
                        "submission_id": "sub_qual_cancel_01",
                        "step_id": "step_inflight",
                        "label": "In-flight collaboration turn",
                        "status": "active",
                    })
                    .to_string(),
                    "2026-01-15T17:00:05Z",
                )
                .unwrap(),
            ],
        })
        .await
        .expect("start cancellable turn");

    harness
        .mutations()
        .update_resource(UpdateResourceMutation {
            actor_principal_id: owner_domain.id().clone(),
            room_id: collab_room_id.clone(),
            resource_id: cancel_sub_id.clone(),
            expected_room_revision: Some(Revision::new(3).unwrap()),
            final_room_revision_json_pointer: None,
            state_json: json!({"status": "cancelled"}).to_string(),
            occurred_at: "2026-01-15T17:00:06Z".to_owned(),
            events: vec![
                NewEvent::new(
                    EventId::parse("evt_qual_collab.0004").unwrap(),
                    "submission.filing",
                    json!({
                        "submission_id": "sub_qual_cancel_01",
                        "step_id": "step_cancelled",
                        "label": "Cancelled by room owner",
                        "status": "skipped",
                    })
                    .to_string(),
                    "2026-01-15T17:00:06Z",
                )
                .unwrap(),
            ],
        })
        .await
        .expect("cancel turn");

    // Late result carrying pre-cancellation revision 3 is rejected.
    let late_update = harness
        .mutations()
        .update_resource(UpdateResourceMutation {
            actor_principal_id: wire_domain.id().clone(),
            room_id: collab_room_id.clone(),
            resource_id: cancel_sub_id.clone(),
            expected_room_revision: Some(Revision::new(3).unwrap()),
            final_room_revision_json_pointer: None,
            state_json: json!({"status": "late_overwrite"}).to_string(),
            occurred_at: "2026-01-15T17:00:07Z".to_owned(),
            events: vec![
                NewEvent::new(
                    EventId::parse("evt_qual_collab.late").unwrap(),
                    "submission.filing",
                    json!({
                        "submission_id": "sub_qual_cancel_01",
                        "step_id": "step_late",
                        "label": "Late completion must be rejected",
                        "status": "complete",
                    })
                    .to_string(),
                    "2026-01-15T17:00:07Z",
                )
                .unwrap(),
            ],
        })
        .await
        .expect_err("late result against cancelled turn must fail");
    assert!(matches!(
        late_update,
        MutationError::StaleRevision { expected, actual }
            if expected.get() == 3 && actual.get() == 4
    ));

    // 5. Revoke Risk Desk membership mid-flight -> both late tool invocation and late
    //    mutation fail closed without writing events or recording tool invocations.
    sqlx::query("DELETE FROM room_members WHERE room_id = ? AND principal_id = ?")
        .bind(COLLAB_ROOM_ID)
        .bind(RISK_BOT_PRINCIPAL.principal_id)
        .execute(harness.pool())
        .await
        .expect("revoke risk bot in collaboration room");

    let denied_tool = harness
        .invoke_tool(
            &mut fixture.tool_broker,
            ToolCallRequest {
                tool_name: "mandate_policy.check_caps".to_owned(),
                room_id: COLLAB_ROOM_ID.to_owned(),
                actor_principal_id: RISK_BOT_PRINCIPAL.principal_id.to_owned(),
                resource_id: "res_late_tool_001".to_owned(),
                arguments: json!({"mandate_id": "mandate_demo_v1", "symbol": "ARCA"}),
            },
        )
        .await
        .expect_err("revoked bot late tool call must be rejected");
    assert!(matches!(
        denied_tool,
        HarnessError::ToolBroker(ToolBrokerError::Unauthorized(_))
    ));
    assert!(fixture.tool_broker.invocations().is_empty());

    let denied_late_mutation = harness
        .mutations()
        .create_resource(CreateResourceMutation {
            actor_principal_id: risk_domain.id().clone(),
            operation: "qual.revoked_late".to_owned(),
            idempotency_key: IdempotencyKey::parse("qual-revoked:0001").unwrap(),
            request_fingerprint: RequestFingerprint::from_bytes(b"qual-revoked-late"),
            room_id: collab_room_id.clone(),
            resource_id: ResourceId::parse("ctb_revoked_late").unwrap(),
            expected_room_revision: None,
            unmatchable_expected_room_revision: None,
            final_room_revision_json_pointer: None,
            state_json: json!({"status": "revoked"}).to_string(),
            occurred_at: "2026-01-15T17:00:08Z".to_owned(),
            events: vec![
                NewEvent::new(
                    EventId::parse("evt_qual_collab.revoked").unwrap(),
                    "contribution.created",
                    json!({
                        "contribution_id": "ctb_revoked_late",
                        "order": 3,
                        "author": {
                            "principal_id": RISK_BOT_PRINCIPAL.principal_id,
                            "kind": RISK_BOT_PRINCIPAL.kind,
                            "display_name": RISK_BOT_PRINCIPAL.display_name,
                            "handle": "@risk",
                        },
                        "contribution_kind": "dispatch",
                        "title": "Revoked late contribution",
                        "summary": "Must fail closed.",
                        "status": "filed",
                        "stance": "challenges",
                    })
                    .to_string(),
                    "2026-01-15T17:00:08Z",
                )
                .unwrap(),
            ],
        })
        .await
        .expect_err("revoked bot late mutation must fail closed");
    assert!(matches!(
        denied_late_mutation,
        MutationError::ActorNotRoomMember
    ));

    // 6. Verify live SSE stream + SQLite transcript preserve exact 4 committed events,
    //    strict contiguous room_seq 1..=4, attribution and causation, and zero late frames.
    let live_frames = collab_sse
        .collect_domain_events(4, SSE_TIMEOUT)
        .await
        .expect("receive exactly 4 committed collaboration SSE frames");
    let durable = harness
        .durable_event_envelopes(COLLAB_ROOM_ID)
        .await
        .expect("durable collaboration events");
    assert_eq!(durable.len(), 4);
    assert_eq!(
        live_frames.iter().map(|f| f.id).collect::<Vec<_>>(),
        vec![Some(1), Some(2), Some(3), Some(4)]
    );
    for (frame, envelope) in live_frames.iter().zip(durable.iter()) {
        assert_eq!(frame.data, *envelope);
        assert_eq!(envelope["room_id"], COLLAB_ROOM_ID);
        assert_eq!(envelope["cause"]["kind"], "mutation");
        assert!(envelope["cause"]["actor_principal_id"].is_string());
    }
    assert_eq!(
        durable[0]["cause"]["actor_principal_id"],
        WIRE_BOT_PRINCIPAL.principal_id
    );
    assert_eq!(
        durable[0]["payload"]["author"]["principal_id"],
        WIRE_BOT_PRINCIPAL.principal_id
    );
    let slot_actor = durable[1]["cause"]["actor_principal_id"]
        .as_str()
        .expect("slot winner actor");
    assert!(
        BTreeSet::from([
            RISK_BOT_PRINCIPAL.principal_id,
            SYNTH_BOT_PRINCIPAL.principal_id,
        ])
        .contains(slot_actor)
    );
    assert_eq!(durable[1]["payload"]["author"]["principal_id"], slot_actor);
    assert_eq!(
        durable[2]["cause"]["actor_principal_id"],
        OWNER_PRINCIPAL.principal_id
    );
    assert_eq!(durable[2]["payload"]["status"], "active");
    assert_eq!(
        durable[3]["cause"]["actor_principal_id"],
        OWNER_PRINCIPAL.principal_id
    );
    assert_eq!(durable[3]["payload"]["status"], "skipped");

    // Confirm no unexpected late domain event appears on the live SSE stream across at least
    // one full background dispatcher retry interval (DEFAULT_DISPATCH_RETRY_INTERVAL = 250ms).
    let unexpected_extra = collab_sse
        .collect_domain_events(1, Duration::from_millis(320))
        .await;
    assert!(
        matches!(unexpected_extra, Err(HarnessError::Timeout(_))),
        "rejected excess handoffs and late results must never emit SSE frames: {unexpected_extra:?}"
    );

    // Also verify late HTTP submission on NIGHT_WIRE_ROOM_ID carrying stale revision returns 409.
    let first_http = owner
        .submit_night_wire(
            NIGHT_WIRE_ROOM_ID,
            NIGHT_WIRE_STARTER_PROMPT,
            "qual-late-http:0001",
            Some(0),
        )
        .await
        .expect("first Night Wire HTTP submission");
    assert_eq!(first_http.status, StatusCode::OK);
    let late_http = owner
        .submit_night_wire(
            NIGHT_WIRE_ROOM_ID,
            NIGHT_WIRE_STARTER_PROMPT,
            "qual-late-http:0002",
            Some(0),
        )
        .await
        .expect("late Night Wire HTTP submission");
    assert_eq!(late_http.status, StatusCode::CONFLICT);
    assert_problem_conflict(&late_http.headers, &late_http.body, "stale_revision");

    drop(collab_sse);
    drop(owner);
    drop(collaborator);
    harness
        .shutdown()
        .await
        .expect("shutdown collaboration harness");
}
