use axum::http::StatusCode;
use serde_json::json;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::Duration;
use terminalq_api::config::env_home;
use terminalq_api::health::HealthStatus;
use terminalq_api::sse::SseService;
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::room::RoomId;
use terminalq_qualification::fixtures::{
    COLLABORATOR_PRINCIPAL, DEFAULT_HEARTBEAT_TIMESTAMP, FixedUtcClock, NIGHT_WIRE_ROOM_ID,
    OUTSIDER_PRINCIPAL, OWNER_PRINCIPAL, QualificationFixture, SCRIPTED_ROOM_ID, SECONDARY_ROOM_ID,
    SYNTHETIC_BOOTSTRAP_VALUE, ScriptedToolBroker, ToolBrokerError, ToolCallRequest,
    WIRE_BOT_PRINCIPAL, validate_offline_value,
};
use terminalq_qualification::harness::{
    HarnessConfig, HarnessError, SyntheticQualificationHarness, execute_qualification_run,
    parse_sse_frame,
};
use terminalq_runtime::clock::ScriptedClock;
use terminalq_runtime::ids::ScriptedIdentifiers;
use terminalq_runtime::submission::NIGHT_WIRE_STARTER_PROMPT;
use terminalq_runtime::synthetic::ScriptedScheduler;
use terminalq_store::STORE_SCHEMA_VERSION;
use terminalq_store::migrations;

#[tokio::test]
async fn synthetic_harness_exercises_production_stack_against_isolated_demo_storage() {
    let mut fixture = QualificationFixture::night_wire_default().expect("default fixture");
    let harness = SyntheticQualificationHarness::boot(&fixture, HarnessConfig::default())
        .await
        .expect("boot isolated synthetic qualification harness");

    // 1. Storage isolation & versioned migrations (`STORE_SCHEMA_VERSION >= 4`).
    assert_eq!(harness.schema_version(), STORE_SCHEMA_VERSION);
    const {
        assert!(STORE_SCHEMA_VERSION >= 4);
    }
    assert!(harness.store_path().is_file());
    assert!(
        !harness.live_store_path().exists(),
        "synthetic qualification must never create or touch the live store"
    );
    assert_ne!(harness.home_path(), env_home().as_path());
    let inspected = migrations::inspect(harness.pool())
        .await
        .expect("inspect migrated isolated store");
    assert_eq!(inspected.version, STORE_SCHEMA_VERSION);
    let journal_mode: String = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(harness.pool())
        .await
        .expect("read SQLite journal_mode");
    assert_eq!(journal_mode.to_ascii_lowercase(), "wal");

    // 2. Authentication bootstrap (`tq_session` cookie), single-use secret consumption,
    //    and unauthenticated rejection.
    let mut owner = harness.client_for(OWNER_PRINCIPAL);
    let unauthenticated = owner
        .get_session_unauthenticated()
        .await
        .expect("unauthenticated session check");
    assert_eq!(unauthenticated.status, StatusCode::UNAUTHORIZED);
    assert_eq!(unauthenticated.body["code"], "unauthorized");

    let wrong_bootstrap = owner
        .bootstrap("0000000000000000000000000000000000000000000000000000000000000000")
        .await
        .expect("wrong bootstrap secret response");
    assert_eq!(wrong_bootstrap.status, StatusCode::UNAUTHORIZED);

    let bootstrapped = owner
        .bootstrap(SYNTHETIC_BOOTSTRAP_VALUE)
        .await
        .expect("valid bootstrap exchange");
    assert_eq!(bootstrapped.status, StatusCode::OK);
    assert!(owner.cookie().is_some_and(|c| c.starts_with("tq_session=")));

    let replay_bootstrap = owner
        .bootstrap(SYNTHETIC_BOOTSTRAP_VALUE)
        .await
        .expect("replayed bootstrap secret response");
    assert_eq!(replay_bootstrap.status, StatusCode::UNAUTHORIZED);

    let session = owner.get_session().await.expect("authenticated session");
    assert_eq!(session.status, StatusCode::OK);
    assert_eq!(
        session.body["principal"]["principal_id"],
        OWNER_PRINCIPAL.principal_id
    );
    assert_eq!(session.body["mode"], "synthetic");

    // 3. Health readiness reports ready + isolated synthetic mode.
    let health = owner.get_health().await.expect("health response");
    assert_eq!(health.status, StatusCode::OK);
    assert_eq!(health.body["status"], HealthStatus::Ready.as_str());
    assert_eq!(health.body["mode"], "synthetic");
    assert_eq!(health.body["schema_version"], STORE_SCHEMA_VERSION);
    assert_eq!(health.body["store_configured"], true);
    assert_eq!(health.body["synthetic_isolated"], true);

    // 4. Preferences persistence + optimistic concurrency via REST.
    let prefs = owner.get_preferences().await.expect("initial preferences");
    assert_eq!(prefs.status, StatusCode::OK);
    let rev = prefs.body["revision"]
        .as_i64()
        .expect("preference revision");
    let updated = owner
        .put_preferences(Some(SECONDARY_ROOM_ID), Some(rev))
        .await
        .expect("update preferences");
    assert_eq!(updated.status, StatusCode::OK);
    assert_eq!(updated.body["last_selected_room_id"], SECONDARY_ROOM_ID);
    assert_eq!(updated.body["last_selected_status"], "available");
    let stale_pref = owner
        .put_preferences(Some(NIGHT_WIRE_ROOM_ID), Some(rev))
        .await
        .expect("stale preference update");
    assert_eq!(stale_pref.status, StatusCode::CONFLICT);
    assert_eq!(stale_pref.body["code"], "stale_revision");

    // 5. Authorization boundaries across REST, SSE, `SyntheticRuntime` and tool brokerage.
    let outsider = harness
        .authenticated_client(OUTSIDER_PRINCIPAL)
        .await
        .expect("bootstrap synthetic outsider");
    let outsider_snapshot = outsider
        .get_room_snapshot(NIGHT_WIRE_ROOM_ID)
        .await
        .expect("outsider snapshot attempt");
    assert_eq!(outsider_snapshot.status, StatusCode::NOT_FOUND);
    let outsider_submit = outsider
        .submit_night_wire(
            NIGHT_WIRE_ROOM_ID,
            NIGHT_WIRE_STARTER_PROMPT,
            "outsider-key:0001",
            Some(0),
        )
        .await
        .expect("outsider submission attempt");
    assert_eq!(outsider_submit.status, StatusCode::FORBIDDEN);
    assert_eq!(outsider_submit.body["code"], "forbidden");
    let outsider_sse = outsider
        .open_sse_response(NIGHT_WIRE_ROOM_ID, None, true)
        .await
        .expect("outsider SSE attempt");
    assert_eq!(outsider_sse.status(), StatusCode::FORBIDDEN);
    let outsider_pref = outsider
        .put_preferences(Some(NIGHT_WIRE_ROOM_ID), Some(1))
        .await
        .expect("outsider preference selection");
    assert_eq!(outsider_pref.status, StatusCode::FORBIDDEN);

    let unauthorized_tool = harness
        .invoke_tool(
            &mut fixture.tool_broker,
            ToolCallRequest {
                tool_name: "synthetic_book.read_positions".to_owned(),
                room_id: NIGHT_WIRE_ROOM_ID.to_owned(),
                actor_principal_id: OUTSIDER_PRINCIPAL.principal_id.to_owned(),
                resource_id: "res_book_snapshot_001".to_owned(),
                arguments: json!({"book_id": "book_synthetic_demo"}),
            },
        )
        .await
        .expect_err("outsider tool invocation must be rejected");
    assert!(matches!(
        unauthorized_tool,
        HarnessError::ToolBroker(ToolBrokerError::Unauthorized(_))
    ));
    assert!(
        fixture.tool_broker.invocations().is_empty(),
        "denied tool invocation must not execute or record an invocation"
    );

    // 6. Authorized tool brokerage records canonical invocations and fails closed on missing scripts.
    let missing_script = harness
        .invoke_tool(
            &mut fixture.tool_broker,
            ToolCallRequest {
                tool_name: "live_broker.place_order".to_owned(),
                room_id: NIGHT_WIRE_ROOM_ID.to_owned(),
                actor_principal_id: OWNER_PRINCIPAL.principal_id.to_owned(),
                resource_id: "res_unscripted_001".to_owned(),
                arguments: json!({"symbol": "ARCA"}),
            },
        )
        .await
        .expect_err("missing scripted tool response must fail explicitly");
    assert!(matches!(
        missing_script,
        HarnessError::ToolBroker(ToolBrokerError::MissingScriptedResponse { .. })
    ));

    for request in fixture.tool_requests {
        let record = harness
            .invoke_tool(&mut fixture.tool_broker, request)
            .await
            .expect("authorized scripted tool succeeds");
        assert!(record.authorized);
        assert_eq!(record.status, "completed");
    }
    assert_eq!(fixture.tool_broker.invocations().len(), 2);

    // 7. Live SSE delivery driven by `EventDispatcher` when `SyntheticRuntime` commits.
    let collaborator = harness
        .authenticated_client(COLLABORATOR_PRINCIPAL)
        .await
        .expect("bootstrap synthetic collaborator");
    let mut live_scripted_sse = collaborator
        .open_sse_stream(SCRIPTED_ROOM_ID, None)
        .await
        .expect("collaborator opens live scripted room SSE");
    let synthetic_run = harness
        .run_scripted_runtime(
            fixture.synthetic_plan,
            fixture.clock,
            fixture.identifiers,
            fixture.scheduler,
            fixture.adapter,
        )
        .await
        .expect("scripted runtime succeeds");
    let live_frames = live_scripted_sse
        .collect_domain_events(synthetic_run.events.len(), Duration::from_secs(5))
        .await
        .expect("receive live dispatched SSE frames");
    assert_eq!(live_frames.len(), 3);
    assert_eq!(
        live_frames
            .iter()
            .map(|frame| (frame.id, frame.event.as_str()))
            .collect::<Vec<_>>(),
        vec![
            (Some(1), "submission.filing"),
            (Some(2), "contribution.created"),
            (Some(3), "artifact.published"),
        ]
    );
    drop(live_scripted_sse);

    // 8. Production Night Wire submission, authoritative snapshot and `Last-Event-ID` SSE replay.
    let submitted = owner
        .submit_night_wire(
            NIGHT_WIRE_ROOM_ID,
            NIGHT_WIRE_STARTER_PROMPT,
            "qual-live:0001",
            Some(0),
        )
        .await
        .expect("Night Wire submission");
    assert_eq!(submitted.status, StatusCode::OK);
    assert_eq!(submitted.body["status"], "filed");

    let snapshot = owner
        .get_room_snapshot(NIGHT_WIRE_ROOM_ID)
        .await
        .expect("authoritative Night Wire snapshot");
    assert_eq!(snapshot.status, StatusCode::OK);
    assert_eq!(snapshot.body["room"]["room_id"], NIGHT_WIRE_ROOM_ID);
    assert_eq!(snapshot.body["synthetic"], true);
    assert_eq!(snapshot.body["counts"]["dispatches"], 1);
    assert_eq!(snapshot.body["counts"]["dissent_items"], 1);

    let durable_events = harness
        .durable_event_envelopes(NIGHT_WIRE_ROOM_ID)
        .await
        .expect("durable events from SQLite");
    assert_eq!(durable_events.len(), 12);

    // Replay strictly after Last-Event-ID: 9 should deliver events 10, 11, 12 in order.
    let mut replay_sse = owner
        .open_sse_stream(NIGHT_WIRE_ROOM_ID, Some("9"))
        .await
        .expect("open SSE replay from cursor 9");
    let replayed = replay_sse
        .collect_domain_events(3, Duration::from_secs(5))
        .await
        .expect("receive replayed SSE tail");
    assert_eq!(
        replayed
            .iter()
            .map(|frame| (frame.id, frame.event.as_str()))
            .collect::<Vec<_>>(),
        vec![
            (Some(10), "contribution.created"),
            (Some(11), "artifact.published"),
            (Some(12), "artifact.published"),
        ]
    );
    drop(replay_sse);

    // 9. Deterministic SSE heartbeat clock injection over the same migrated EventStore.
    let fixed_clock =
        Arc::new(FixedUtcClock::parse_rfc3339(DEFAULT_HEARTBEAT_TIMESTAMP).expect("fixed clock"));
    let deterministic_sse: SseService = harness
        .deterministic_sse_service(fixed_clock, Duration::from_millis(20))
        .expect("deterministic SSE service with positive interval");
    let mut stream = deterministic_sse
        .subscribe(
            &PrincipalId::parse(OWNER_PRINCIPAL.principal_id).unwrap(),
            &RoomId::parse(NIGHT_WIRE_ROOM_ID).unwrap(),
            Some("12"),
        )
        .await
        .expect("subscribe at head cursor");
    let heartbeat = tokio::time::timeout(Duration::from_secs(2), stream.next_frame())
        .await
        .expect("heartbeat arrives promptly")
        .expect("heartbeat frame");
    assert_eq!(heartbeat.event(), "heartbeat");
    assert_eq!(heartbeat.id(), None);
    assert_eq!(heartbeat.data()["at"], DEFAULT_HEARTBEAT_TIMESTAMP);
    assert_eq!(heartbeat.data()["room_id"], NIGHT_WIRE_ROOM_ID);
    drop(stream);

    drop(owner);
    drop(collaborator);
    drop(outsider);
    harness
        .shutdown()
        .await
        .expect("cleanly shut down isolated harness");
}

#[tokio::test]
async fn repeated_clean_executions_produce_identical_canonical_snapshots_and_ordered_events() {
    let first = execute_qualification_run(
        QualificationFixture::night_wire_default().expect("first fixture"),
        HarnessConfig::default(),
    )
    .await
    .expect("first clean qualification run");
    let second = execute_qualification_run(
        QualificationFixture::night_wire_default().expect("second fixture"),
        HarnessConfig::default(),
    )
    .await
    .expect("second clean qualification run");

    assert_eq!(first, second);
    assert_eq!(
        first.canonical_json_bytes().expect("first canonical JSON"),
        second
            .canonical_json_bytes()
            .expect("second canonical JSON"),
        "repeated clean runs from identical initial state and inputs must produce byte-identical canonical JSON"
    );
    assert_eq!(
        first.canonical_sha256().expect("first digest"),
        second.canonical_sha256().expect("second digest")
    );
    assert_eq!(first.schema_version, STORE_SCHEMA_VERSION);
    assert_eq!(first.scripted_room_sse_events.len(), 3);
    assert_eq!(first.night_wire_sse_events.len(), 12);
    assert_eq!(first.night_wire_durable_events.len(), 12);
    assert_eq!(first.tool_invocations.len(), 2);
    // SSE frames delivered over HTTP must match the durable event log 1:1.
    for (sse_frame, durable_envelope) in first
        .night_wire_sse_events
        .iter()
        .zip(first.night_wire_durable_events.iter())
    {
        assert_eq!(sse_frame.data, *durable_envelope);
        assert_eq!(sse_frame.id, durable_envelope["room_seq"].as_i64());
        assert_eq!(
            sse_frame.event.as_str(),
            durable_envelope["event_type"].as_str().unwrap_or("")
        );
    }
}

#[tokio::test]
async fn injected_clock_ids_scheduler_and_adapters_govern_deterministic_output() {
    let baseline = execute_qualification_run(
        QualificationFixture::night_wire_default().expect("baseline fixture"),
        HarnessConfig::default(),
    )
    .await
    .expect("baseline run");

    let build_custom_fixture = || {
        let mut fixture = QualificationFixture::night_wire_default().expect("custom fixture");
        fixture.scheduler =
            ScriptedScheduler::new(["publish_dispatch", "file_submission", "publish_briefing"]);
        fixture.clock = ScriptedClock::new([
            "2030-05-06T07:08:09Z",
            "2030-05-06T07:08:10Z",
            "2030-05-06T07:08:11Z",
            "2030-05-06T07:08:12Z",
        ]);
        fixture.identifiers = ScriptedIdentifiers::new(
            [
                "contribution_injected_01",
                "submission_injected_01",
                "briefing_injected_01",
            ],
            [
                "evt_injected.0001",
                "evt_injected.0002",
                "evt_injected.0003",
            ],
            [
                "injected-key:0001",
                "injected-key:0002",
                "injected-key:0003",
            ],
        );
        fixture.adapter.replace_response(
            "publish_dispatch",
            json!({
                "order": 7,
                "author": {
                    "principal_id": WIRE_BOT_PRINCIPAL.principal_id,
                    "kind": "bot",
                    "display_name": "Injected Wire Desk",
                    "handle": "@injected"
                },
                "contribution_kind": "dispatch",
                "title": "Injected synthetic dispatch",
                "summary": "Proves injected adapter responses govern canonical snapshots and SSE.",
                "status": "filed",
                "stance": "challenges"
            }),
        );
        fixture
            .tool_broker
            .replace_response(
                "mandate_policy.check_caps",
                json!({
                    "mandate_id": "mandate_injected_v2",
                    "within_cap": false,
                    "headroom_bps": -50,
                    "synthetic": true
                }),
            )
            .expect("replace scripted tool response");
        fixture.heartbeat_timestamp = FixedUtcClock::parse_rfc3339("2030-05-06T07:09:00Z")
            .expect("custom heartbeat timestamp")
            .timestamp();
        fixture
    };

    let custom_config = HarnessConfig::default().with_heartbeat_interval(Duration::from_millis(15));
    let custom_first = execute_qualification_run(build_custom_fixture(), custom_config.clone())
        .await
        .expect("first custom run");
    let custom_second = execute_qualification_run(build_custom_fixture(), custom_config)
        .await
        .expect("second custom run");

    // Repeated clean runs of the modified injection remain byte-identical.
    assert_eq!(custom_first, custom_second);
    assert_eq!(
        custom_first.canonical_json_bytes().expect("custom JSON 1"),
        custom_second.canonical_json_bytes().expect("custom JSON 2")
    );
    // And differ deterministically from the baseline across every injected seam.
    assert_ne!(
        custom_first.canonical_sha256().expect("custom digest"),
        baseline.canonical_sha256().expect("baseline digest")
    );
    assert_eq!(custom_first.night_wire_heartbeat.event, "heartbeat");
    assert_eq!(custom_first.night_wire_heartbeat.id, None);
    assert_eq!(
        custom_first.night_wire_heartbeat.data["at"],
        "2030-05-06T07:09:00Z"
    );
    assert_eq!(
        baseline.night_wire_heartbeat.data["at"],
        DEFAULT_HEARTBEAT_TIMESTAMP
    );
    assert_eq!(
        custom_first.scripted_room_sse_events[0].event,
        "contribution.created"
    );
    assert_eq!(
        custom_first.scripted_room_sse_events[0].data["event_id"],
        "evt_injected.0001"
    );
    assert_eq!(
        custom_first.scripted_room_sse_events[0].data["occurred_at"],
        "2030-05-06T07:08:09Z"
    );
    assert_eq!(
        custom_first.scripted_room_sse_events[0].data["entity_id"],
        "contribution_injected_01"
    );
    assert_eq!(
        custom_first.scripted_room_sse_events[0].data["payload"]["title"],
        "Injected synthetic dispatch"
    );
    assert_eq!(
        custom_first.synthetic_runtime["snapshot"]["captured_at"],
        "2030-05-06T07:08:12Z"
    );
    assert_eq!(
        custom_first.tool_invocations[1].output["mandate_id"],
        "mandate_injected_v2"
    );
    assert_eq!(custom_first.tool_invocations[1].output["within_cap"], false);
}

#[tokio::test]
async fn gated_submission_exposes_deterministic_staged_sse_before_finalization() {
    let fixture = QualificationFixture::night_wire_default().expect("default fixture");
    let harness = SyntheticQualificationHarness::boot(
        &fixture,
        HarnessConfig::default().with_gated_submissions(),
    )
    .await
    .expect("boot gated harness");
    let owner = harness
        .authenticated_client(OWNER_PRINCIPAL)
        .await
        .expect("bootstrap owner");

    let mut sse = owner
        .open_sse_stream(NIGHT_WIRE_ROOM_ID, None)
        .await
        .expect("open live SSE stream");

    let submit_task = owner.spawn_night_wire_submission(
        NIGHT_WIRE_ROOM_ID,
        NIGHT_WIRE_STARTER_PROMPT,
        "qual-gated:0001",
        Some(0),
    );

    // Observe the durable staged progress events (sequences 1..=2) over live SSE
    // while finalization is deterministically paused on the injected gate.
    let staged_frames = sse
        .collect_domain_events(2, Duration::from_secs(5))
        .await
        .expect("observe staged progress events over live SSE");
    assert_eq!(
        staged_frames
            .iter()
            .map(|frame| (
                frame.id,
                frame.event.as_str(),
                frame.data["payload"]["status"].as_str()
            ))
            .collect::<Vec<_>>(),
        vec![
            (Some(1), "submission.filing", Some("pending")),
            (Some(2), "submission.filing", Some("active")),
        ]
    );
    assert!(
        !submit_task.is_finished(),
        "gated submission must remain held until the deterministic gate is released"
    );

    // Inspect interim authoritative snapshot while paused on the gate.
    let interim_snapshot = owner
        .get_room_snapshot(NIGHT_WIRE_ROOM_ID)
        .await
        .expect("interim snapshot while staged");
    assert_eq!(interim_snapshot.status, StatusCode::OK);
    assert!(interim_snapshot.body["filing"]["completed_at"].is_null());
    assert_eq!(
        interim_snapshot.body["filing"]["steps"][0]["status"],
        "active"
    );

    assert!(harness.release_progress_gate());
    let response = submit_task
        .await
        .expect("submission task joins")
        .expect("submission HTTP response");
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.body["status"], "filed");

    let remaining_frames = sse
        .collect_domain_events(10, Duration::from_secs(5))
        .await
        .expect("observe finalization events over live SSE");
    assert_eq!(remaining_frames.first().and_then(|f| f.id), Some(3));
    assert_eq!(remaining_frames.last().and_then(|f| f.id), Some(12));
    assert_eq!(
        remaining_frames.last().map(|f| f.event.as_str()),
        Some("artifact.published")
    );

    drop(sse);
    drop(owner);
    harness.shutdown().await.expect("shutdown gated harness");
}

#[tokio::test]
async fn offline_fixture_guards_reject_credentials_and_external_urls() {
    for forbidden in [
        json!({"api_key": "synthetic-leak"}),
        json!({"BearerToken": "synthetic-leak"}),
        json!({"endpoint": "https://api.example.test/v1"}),
        json!({"endpoint": "HTTPS://api.example.test/v1"}),
        json!({"endpoint": "HTTP://127.0.0.1:8080/v1"}),
        json!({"endpoint": "wss://stream.example.test/events"}),
        json!({"endpoint": "ws://127.0.0.1:8080/socket"}),
        json!({"endpoint": "ftp://files.example.test/archive"}),
        json!({"note": "Fetch data from https://api.example.test/v1 before filing"}),
    ] {
        assert!(
            validate_offline_value(&forbidden).is_err(),
            "offline guard must reject {forbidden}"
        );
        assert!(
            ScriptedToolBroker::new(
                [("unsafe_tool", forbidden.clone())],
                ["inv_1"],
                ["2026-01-15T14:29:15Z"]
            )
            .is_err(),
            "scripted tool broker must reject {forbidden}"
        );
    }
}

#[tokio::test]
async fn strict_sse_frame_parser_enforces_events_contract_rules() {
    let valid_durable = "id: 1\nevent: submission.filing\ndata: {\"room_seq\":1,\"event_type\":\"submission.filing\"}";
    let parsed = parse_sse_frame(valid_durable)
        .expect("valid durable frame parses")
        .expect("non-empty frame");
    assert_eq!(parsed.id, Some(1));
    assert_eq!(parsed.event, "submission.filing");

    let valid_heartbeat =
        "event: heartbeat\ndata: {\"at\":\"2026-01-15T14:30:00Z\",\"room_id\":\"room_night_wire\"}";
    let parsed_hb = parse_sse_frame(valid_heartbeat)
        .expect("valid heartbeat parses")
        .expect("non-empty heartbeat");
    assert_eq!(parsed_hb.id, None);
    assert_eq!(parsed_hb.event, "heartbeat");

    let valid_reset = "event: reset\ndata: {\"required\":true,\"reason\":\"sequence_gap\",\"snapshot_url\":\"/api/v1/rooms/room_night_wire/snapshot\"}";
    let parsed_reset = parse_sse_frame(valid_reset)
        .expect("valid reset parses")
        .expect("non-empty reset");
    assert_eq!(parsed_reset.id, None);
    assert_eq!(parsed_reset.event, "reset");

    // Comment-only keepalive blocks return Ok(None).
    assert_eq!(
        parse_sse_frame(": keep-alive").expect("comment block"),
        None
    );

    for invalid in [
        // Negative, zero, or signed id values.
        "id: -1\nevent: submission.filing\ndata: {\"room_seq\":-1,\"event_type\":\"submission.filing\"}",
        "id: 0\nevent: submission.filing\ndata: {\"room_seq\":0,\"event_type\":\"submission.filing\"}",
        "id: +1\nevent: submission.filing\ndata: {\"room_seq\":1,\"event_type\":\"submission.filing\"}",
        // Empty event name and invalid durable event name shapes.
        "id: 1\nevent: \ndata: {\"room_seq\":1,\"event_type\":\"\"}",
        "id: 1\nevent: submission\ndata: {\"room_seq\":1,\"event_type\":\"submission\"}",
        "id: 1\nevent: Submission.Filing\ndata: {\"room_seq\":1,\"event_type\":\"Submission.Filing\"}",
        // Embedded blank line inside one frame block.
        "id: 1\n\nevent: submission.filing\ndata: {\"room_seq\":1,\"event_type\":\"submission.filing\"}",
        // Control frames with forbidden id.
        "id: 1\nevent: heartbeat\ndata: {\"at\":\"2026-01-15T14:30:00Z\",\"room_id\":\"room_night_wire\"}",
        "id: 1\nevent: reset\ndata: {\"required\":true,\"reason\":\"sequence_gap\",\"snapshot_url\":\"/api/v1/rooms/room_night_wire/snapshot\"}",
        // Control frame schema violations (missing fields, extra keys, bad enum/url/timestamp).
        "event: heartbeat\ndata: {}",
        "event: heartbeat\ndata: {\"at\":\"2026-01-15T14:30:00Z\",\"room_id\":\"room_night_wire\",\"extra\":1}",
        "event: heartbeat\ndata: {\"at\":\"not-a-timestamp\",\"room_id\":\"room_night_wire\"}",
        "event: heartbeat\ndata: {\"at\":\"2026-01-15T14:30:00Z\",\"room_id\":\"badroom\"}",
        "event: reset\ndata: {}",
        "event: reset\ndata: {\"required\":false,\"reason\":\"sequence_gap\",\"snapshot_url\":\"/api/v1/rooms/room_night_wire/snapshot\"}",
        "event: reset\ndata: {\"required\":true,\"reason\":\"unknown_reason\",\"snapshot_url\":\"/api/v1/rooms/room_night_wire/snapshot\"}",
        "event: reset\ndata: {\"required\":true,\"reason\":\"sequence_gap\",\"snapshot_url\":\"/api/v2/rooms/room_night_wire/snapshot\"}",
        "event: reset\ndata: {\"required\":true,\"reason\":\"sequence_gap\",\"snapshot_url\":\"/api/v1/rooms/room_night_wire/snapshot\",\"extra\":true}",
        // Durable frame missing id.
        "event: submission.filing\ndata: {\"room_seq\":1,\"event_type\":\"submission.filing\"}",
        // Unknown SSE field.
        "id: 1\nevent: submission.filing\nretry: 1000\ndata: {\"room_seq\":1,\"event_type\":\"submission.filing\"}",
        // Out-of-order fields (`event` before `id`, `data` before `event`).
        "event: submission.filing\nid: 1\ndata: {\"room_seq\":1,\"event_type\":\"submission.filing\"}",
        "data: {\"at\":\"2026-01-15T14:30:00Z\",\"room_id\":\"room_night_wire\"}\nevent: heartbeat",
        // Multi-line data violates single-line minified JSON contract.
        "id: 1\nevent: submission.filing\ndata: {\"room_seq\":1,\ndata: \"event_type\":\"submission.filing\"}",
        // Non-object JSON data.
        "event: heartbeat\ndata: [1,2,3]",
        // Mismatched envelope room_seq or event_type.
        "id: 2\nevent: submission.filing\ndata: {\"room_seq\":1,\"event_type\":\"submission.filing\"}",
        "id: 1\nevent: submission.filing\ndata: {\"room_seq\":1,\"event_type\":\"artifact.published\"}",
    ] {
        assert!(
            parse_sse_frame(invalid).is_err(),
            "strict SSE parser must reject invalid frame: {invalid:?}"
        );
    }
}

#[tokio::test]
async fn harness_rejects_zero_heartbeat_interval_and_unconsumed_tool_scripts() {
    let fixture = QualificationFixture::night_wire_default().expect("default fixture");
    let zero_interval_err = SyntheticQualificationHarness::boot(
        &fixture,
        HarnessConfig::default().with_heartbeat_interval(Duration::ZERO),
    )
    .await
    .err()
    .expect("zero heartbeat interval must fail closed");
    assert!(matches!(zero_interval_err, HarnessError::Fixture(_)));

    let harness = SyntheticQualificationHarness::boot(&fixture, HarnessConfig::default())
        .await
        .expect("boot harness for direct deterministic_sse_service validation");
    let fixed_clock =
        Arc::new(FixedUtcClock::parse_rfc3339(DEFAULT_HEARTBEAT_TIMESTAMP).expect("fixed clock"));
    let direct_zero_err = harness
        .deterministic_sse_service(fixed_clock, Duration::ZERO)
        .expect_err("direct deterministic_sse_service must reject zero interval without panicking");
    assert!(matches!(direct_zero_err, HarnessError::Fixture(_)));
    harness.shutdown().await.expect("shutdown harness");

    // Dropping one tool request leaves unused scripted invocation ID/timestamp -> must fail.
    let mut unconsumed_fixture =
        QualificationFixture::night_wire_default().expect("default fixture");
    unconsumed_fixture.tool_requests.pop();
    let unconsumed_err = execute_qualification_run(unconsumed_fixture, HarnessConfig::default())
        .await
        .expect_err("unconsumed scripted tool ids/timestamps must fail qualification run");
    assert!(matches!(unconsumed_err, HarnessError::ToolBroker(_)));
}

#[tokio::test]
async fn loopback_server_serves_ready_synthetic_health_over_local_tcp() {
    let fixture = QualificationFixture::night_wire_default().expect("default fixture");
    let harness = SyntheticQualificationHarness::boot(&fixture, HarnessConfig::default())
        .await
        .expect("boot harness for loopback server");
    let (server, _secret) = harness
        .bind_loopback_server(OWNER_PRINCIPAL)
        .await
        .expect("bind loopback server");
    let addr = server.addr();
    assert!(addr.ip().is_loopback());

    let response_text = tokio::task::spawn_blocking(move || {
        let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2))
            .expect("connect to loopback qualification server");
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .expect("set read timeout");
        let request =
            format!("GET /api/v1/health HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
        stream
            .write_all(request.as_bytes())
            .expect("write HTTP request");
        let mut response = String::new();
        stream
            .read_to_string(&mut response)
            .expect("read HTTP response");
        response
    })
    .await
    .expect("blocking loopback probe joins");

    assert!(
        response_text.starts_with("HTTP/1.1 200 OK"),
        "unexpected loopback health response: {response_text}"
    );
    let body = response_text
        .split_once("\r\n\r\n")
        .map(|(_, body)| body)
        .expect("HTTP response body separator");
    let health: serde_json::Value = serde_json::from_str(body).expect("parse health JSON");
    assert_eq!(health["status"], "ready");
    assert_eq!(health["mode"], "synthetic");
    assert_eq!(health["schema_version"], STORE_SCHEMA_VERSION);
    assert_eq!(health["synthetic_isolated"], true);

    server.shutdown().await;
    harness.shutdown().await.expect("shutdown loopback harness");
}

#[tokio::test]
async fn revoking_membership_in_sqlite_immediately_blocks_rest_sse_and_tool_brokerage() {
    let mut fixture = QualificationFixture::night_wire_default().expect("default fixture");
    let harness = SyntheticQualificationHarness::boot(&fixture, HarnessConfig::default())
        .await
        .expect("boot harness for revocation test");
    let collaborator = harness
        .authenticated_client(COLLABORATOR_PRINCIPAL)
        .await
        .expect("bootstrap collaborator");

    // Before revocation, collaborator can read snapshot, open SSE and invoke tools.
    let allowed_snapshot = collaborator
        .get_room_snapshot(NIGHT_WIRE_ROOM_ID)
        .await
        .expect("allowed snapshot");
    assert_eq!(allowed_snapshot.status, StatusCode::OK);
    let allowed_tool = harness
        .invoke_tool(
            &mut fixture.tool_broker,
            ToolCallRequest {
                tool_name: "synthetic_book.read_positions".to_owned(),
                room_id: NIGHT_WIRE_ROOM_ID.to_owned(),
                actor_principal_id: COLLABORATOR_PRINCIPAL.principal_id.to_owned(),
                resource_id: "res_book_snapshot_collab".to_owned(),
                arguments: json!({"book_id": "book_synthetic_demo"}),
            },
        )
        .await
        .expect("member tool call succeeds before revocation");
    assert!(allowed_tool.authorized);

    // Revoke membership in the live isolated SQLite database.
    sqlx::query("DELETE FROM room_members WHERE room_id = ? AND principal_id = ?")
        .bind(NIGHT_WIRE_ROOM_ID)
        .bind(COLLABORATOR_PRINCIPAL.principal_id)
        .execute(harness.pool())
        .await
        .expect("revoke collaborator membership");

    let revoked_snapshot = collaborator
        .get_room_snapshot(NIGHT_WIRE_ROOM_ID)
        .await
        .expect("revoked snapshot");
    assert_eq!(revoked_snapshot.status, StatusCode::NOT_FOUND);
    let revoked_sse = collaborator
        .open_sse_response(NIGHT_WIRE_ROOM_ID, None, true)
        .await
        .expect("revoked SSE");
    assert_eq!(revoked_sse.status(), StatusCode::FORBIDDEN);
    let revoked_tool = harness
        .invoke_tool(
            &mut fixture.tool_broker,
            ToolCallRequest {
                tool_name: "mandate_policy.check_caps".to_owned(),
                room_id: NIGHT_WIRE_ROOM_ID.to_owned(),
                actor_principal_id: COLLABORATOR_PRINCIPAL.principal_id.to_owned(),
                resource_id: "res_mandate_check_collab".to_owned(),
                arguments: json!({"mandate_id": "mandate_demo_v1"}),
            },
        )
        .await
        .expect_err("revoked member tool invocation must be rejected");
    assert!(matches!(
        revoked_tool,
        HarnessError::ToolBroker(ToolBrokerError::Unauthorized(_))
    ));
    assert_eq!(fixture.tool_broker.invocations().len(), 1);

    drop(collaborator);
    harness
        .shutdown()
        .await
        .expect("shutdown revocation harness");
}
