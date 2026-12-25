use serde_json::{Value, json};
use std::path::PathBuf;
use terminalq_qualification::canonical::{CanonicalComparisonError, compare_canonical_outcomes};
use terminalq_qualification::fixtures::{
    OUTSIDER_PRINCIPAL, ToolBrokerError, ToolCallRequest, WIRE_BOT_PRINCIPAL,
};
use terminalq_qualification::harness::HarnessError;
use terminalq_qualification::scenario::{
    QualificationScenario, ScenarioError, ScenarioSubmissionSchedule, execute_scenario,
};
use terminalq_store::STORE_SCHEMA_VERSION;

fn night_wire_scenario_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../scenarios/qualification/night-wire.json")
}

#[tokio::test]
async fn night_wire_scenario_matches_independently_reviewed_canonical_expectations() {
    let scenario = QualificationScenario::load_file(night_wire_scenario_path())
        .expect("load checked-in Night Wire declarative scenario");
    assert_eq!(scenario.scenario_id, "night-wire-standard");
    assert_eq!(scenario.family, "night_wire");
    assert!(!scenario.reviewed_by.trim().is_empty());

    let result = execute_scenario(&scenario)
        .await
        .expect("Night Wire scenario must match independently reviewed expectations");

    assert_eq!(result.scenario_id, "night-wire-standard");
    assert_eq!(result.outcome.store_schema_version, STORE_SCHEMA_VERSION);
    assert_eq!(result.transitions.len(), 15);
    assert_eq!(result.outcome.durable_events.scripted_room.len(), 3);
    assert_eq!(result.outcome.durable_events.scripted_room_sse.len(), 3);
    assert_eq!(result.outcome.durable_events.night_wire.len(), 12);
    assert_eq!(result.outcome.durable_events.night_wire_sse.len(), 12);
    assert_eq!(result.outcome.adapter_invocations.runtime.len(), 3);
    assert_eq!(result.outcome.adapter_invocations.tools.len(), 2);
    assert_eq!(
        result.outcome.durable_events.night_wire_heartbeat.event,
        "heartbeat"
    );
    assert_eq!(
        result.outcome.durable_events.night_wire_heartbeat.id, None,
        "heartbeat control frame must not carry an SSE id"
    );
    assert_eq!(
        result
            .outcome
            .canonical_sha256()
            .expect("compute canonical digest"),
        result.outcome_sha256
    );
    assert_eq!(result.observed_gated_staged_events, 0);
}

#[tokio::test]
async fn repeated_clean_scenario_executions_produce_identical_canonical_outcomes() {
    let scenario = QualificationScenario::load_file(night_wire_scenario_path())
        .expect("load Night Wire scenario");

    let first = execute_scenario(&scenario)
        .await
        .expect("first clean scenario execution");
    let second = execute_scenario(&scenario)
        .await
        .expect("second clean scenario execution");

    assert_eq!(first.outcome, second.outcome);
    assert_eq!(first.transitions, second.transitions);
    assert_eq!(first.outcome_sha256, second.outcome_sha256);
    assert_eq!(
        first
            .outcome
            .canonical_json_bytes()
            .expect("first canonical JSON"),
        second
            .outcome
            .canonical_json_bytes()
            .expect("second canonical JSON"),
        "repeated clean executions must produce byte-identical canonical outcomes"
    );
}

#[tokio::test]
async fn gated_execution_control_observes_staged_transitions_and_converges_to_canonical_outcome() {
    let mut scenario = QualificationScenario::load_file(night_wire_scenario_path())
        .expect("load Night Wire scenario");
    scenario.execution_controls.submission_schedule = ScenarioSubmissionSchedule::Gated;

    let result = execute_scenario(&scenario)
        .await
        .expect("gated scenario must converge to identical canonical durable outcome");

    assert_eq!(
        result.observed_gated_staged_events, 1,
        "gated execution control must observe staged SSE progress before releasing the gate"
    );
    assert_eq!(result.outcome, scenario.expected_outcome.canonicalized());
}

#[tokio::test]
async fn canonical_comparison_fails_with_exact_mismatch_for_snapshot_id_timestamp_order_causation_and_adapters()
 {
    let baseline = QualificationScenario::load_file(night_wire_scenario_path())
        .expect("load Night Wire scenario");

    // 1. Mutated API snapshot field.
    let mut bad_snapshot = baseline.clone();
    bad_snapshot
        .expected_outcome
        .api_snapshots
        .night_wire_room_snapshot["counts"]["dissent_items"] = json!(99);
    let err = execute_scenario(&bad_snapshot)
        .await
        .expect_err("snapshot mismatch must fail closed");
    match err {
        ScenarioError::OutcomeMismatch(report) => {
            assert!(
                report.has_mismatch_at_prefix(
                    "$.api_snapshots.night_wire_room_snapshot.counts.dissent_items"
                ),
                "expected mismatch path for dissent_items, got: {report}"
            );
        }
        other => panic!("expected OutcomeMismatch for snapshot diff, got: {other}"),
    }

    // 2. Mutated durable event identifier (preserving invariant parity on expected_outcome).
    let mut bad_event_id = baseline.clone();
    let expected_event_id = "evt_tampered.0001";
    bad_event_id.expected_transitions[0].event_id = expected_event_id.to_owned();
    let err = execute_scenario(&bad_event_id)
        .await
        .expect_err("transition identifier mismatch must fail closed");
    assert!(
        matches!(err, ScenarioError::TransitionMismatch { index: 0, .. }),
        "expected TransitionMismatch at index 0, got: {err}"
    );

    // Also test direct canonical outcome diff when event_id differs across durable + SSE.
    let mut expected_id_outcome = baseline.expected_outcome.clone();
    expected_id_outcome.durable_events.scripted_room[0]["event_id"] = json!(expected_event_id);
    expected_id_outcome.durable_events.scripted_room_sse[0].data["event_id"] =
        json!(expected_event_id);
    let id_diff = compare_canonical_outcomes(&expected_id_outcome, &baseline.expected_outcome)
        .expect_err("canonical comparison must reject event_id mismatch");
    match id_diff {
        CanonicalComparisonError::Mismatch(report) => {
            assert!(
                report.has_mismatch_at_prefix("$.durable_events.scripted_room[0].event_id"),
                "expected event_id mismatch path, got: {report}"
            );
        }
        other => panic!("expected Mismatch for event_id, got: {other}"),
    }

    // 3. Mutated timestamp (`occurred_at`).
    let mut expected_ts_outcome = baseline.expected_outcome.clone();
    expected_ts_outcome.durable_events.night_wire[0]["occurred_at"] = json!("2026-01-15T14:29:01Z");
    expected_ts_outcome.durable_events.night_wire_sse[0].data["occurred_at"] =
        json!("2026-01-15T14:29:01Z");
    let ts_diff = compare_canonical_outcomes(&expected_ts_outcome, &baseline.expected_outcome)
        .expect_err("canonical comparison must reject timestamp drift");
    match ts_diff {
        CanonicalComparisonError::Mismatch(report) => {
            assert!(
                report.has_mismatch_at_prefix("$.durable_events.night_wire[0].occurred_at"),
                "expected occurred_at mismatch path, got: {report}"
            );
        }
        other => panic!("expected Mismatch for timestamp, got: {other}"),
    }

    // 4. Mutated causation (`cause.actor_principal_id` and `cause.kind`).
    let mut expected_cause_outcome = baseline.expected_outcome.clone();
    expected_cause_outcome.durable_events.night_wire[0]["cause"]["actor_principal_id"] =
        json!("prn_collaborator_human");
    expected_cause_outcome.durable_events.night_wire_sse[0].data["cause"]["actor_principal_id"] =
        json!("prn_collaborator_human");
    let cause_diff =
        compare_canonical_outcomes(&expected_cause_outcome, &baseline.expected_outcome)
            .expect_err("canonical comparison must reject causation drift");
    match cause_diff {
        CanonicalComparisonError::Mismatch(report) => {
            assert!(
                report.has_mismatch_at_prefix(
                    "$.durable_events.night_wire[0].cause.actor_principal_id"
                ),
                "expected cause.actor_principal_id mismatch path, got: {report}"
            );
        }
        other => panic!("expected Mismatch for causation, got: {other}"),
    }

    // 5. Mutated ordering (swapping two events breaks monotonic sequence invariant or comparison).
    let mut swapped_order = baseline.expected_outcome.clone();
    swapped_order.durable_events.scripted_room.swap(0, 1);
    swapped_order.durable_events.scripted_room_sse.swap(0, 1);
    let order_err = compare_canonical_outcomes(&swapped_order, &baseline.expected_outcome)
        .expect_err("reordered durable events must fail closed");
    assert!(
        matches!(order_err, CanonicalComparisonError::Invariant(_)),
        "expected Invariant failure for out-of-order room_seq, got: {order_err}"
    );

    // 6. Mutated recorded adapter invocation (runtime output & tool invocation_id).
    let mut bad_adapter = baseline.clone();
    bad_adapter.expected_outcome.adapter_invocations.tools[0].invocation_id =
        "tool_inv_9999".to_owned();
    bad_adapter.expected_outcome.adapter_invocations.runtime[0].output["status"] =
        json!("tampered");
    let adapter_err = execute_scenario(&bad_adapter)
        .await
        .expect_err("adapter invocation mismatch must fail closed");
    match adapter_err {
        ScenarioError::OutcomeMismatch(report) => {
            assert!(
                report.has_mismatch_at_prefix("$.adapter_invocations.tools[0].invocation_id"),
                "expected tool invocation_id mismatch path, got: {report}"
            );
            assert!(
                report.has_mismatch_at_prefix("$.adapter_invocations.runtime[0].output.status"),
                "expected runtime adapter output mismatch path, got: {report}"
            );
        }
        other => panic!("expected OutcomeMismatch for adapter invocations, got: {other}"),
    }
}

#[tokio::test]
async fn scenario_rejects_fixture_and_domain_rule_disagreements() {
    let baseline = QualificationScenario::load_file(night_wire_scenario_path())
        .expect("load Night Wire scenario");

    // 1. Domain rule: a bot cannot own a room (`Room::new` rejects non-human owner).
    let mut bot_owner = baseline.clone();
    bot_owner.initial_state.rooms[2].owner_principal_id =
        WIRE_BOT_PRINCIPAL.principal_id.to_owned();
    let bot_err = execute_scenario(&bot_owner)
        .await
        .expect_err("bot room owner must be rejected by domain rules");
    assert!(
        matches!(bot_err, ScenarioError::FixtureDomainDisagreement(_)),
        "expected FixtureDomainDisagreement for bot owner, got: {bot_err}"
    );

    // 2. Domain rule: outsider principal cannot invoke a tool inside a room they are not a member of.
    let mut outsider_tool = baseline.clone();
    outsider_tool.inputs.tool_requests[0] = ToolCallRequest {
        tool_name: "synthetic_book.read_positions".to_owned(),
        room_id: "room_night_wire".to_owned(),
        actor_principal_id: OUTSIDER_PRINCIPAL.principal_id.to_owned(),
        resource_id: "res_book_snapshot_001".to_owned(),
        arguments: json!({"book_id": "book_synthetic_demo", "as_of": "2026-01-15"}),
    };
    let outsider_err = execute_scenario(&outsider_tool)
        .await
        .expect_err("outsider tool call must be rejected by production authorization");
    assert!(
        matches!(
            outsider_err,
            ScenarioError::Harness(HarnessError::ToolBroker(ToolBrokerError::Unauthorized(_)))
        ),
        "expected ToolBrokerError::Unauthorized, got: {outsider_err}"
    );

    // 3. Domain rule: stale `expected_revision` in Night Wire submission fails with 409 Conflict.
    let mut stale_rev = baseline.clone();
    stale_rev.inputs.night_wire_submission.expected_revision = Some(42);
    let stale_err = execute_scenario(&stale_rev)
        .await
        .expect_err("stale expected_revision must fail closed");
    assert!(
        matches!(
            stale_err,
            ScenarioError::Harness(HarnessError::UnexpectedStatus {
                operation: "submit_night_wire",
                status,
                ..
            }) if status == axum::http::StatusCode::CONFLICT
        ),
        "expected 409 Conflict for stale revision, got: {stale_err}"
    );

    // 4. Domain rule: unsupported prompt produces out-of-scope response that disagrees with
    //    expected filed transitions/outcome (never silently accepted).
    let mut unsupported_prompt = baseline.clone();
    unsupported_prompt.inputs.night_wire_submission.prompt =
        "Execute a live market order on an external exchange.".to_owned();
    let scope_err = execute_scenario(&unsupported_prompt)
        .await
        .expect_err("unsupported prompt must fail expectation check");
    assert!(
        matches!(scope_err, ScenarioError::TransitionMismatch { .. }),
        "expected TransitionMismatch when out-of-scope prompt produces no filing transitions, got: {scope_err}"
    );

    // 5. Missing scripted tool response fails closed rather than falling through.
    let mut missing_tool = baseline.clone();
    missing_tool.inputs.tool_requests[0].tool_name = "live_broker.place_order".to_owned();
    let missing_tool_err = execute_scenario(&missing_tool)
        .await
        .expect_err("unscripted tool name must fail closed");
    assert!(
        matches!(
            missing_tool_err,
            ScenarioError::Harness(HarnessError::ToolBroker(
                ToolBrokerError::MissingScriptedResponse { .. }
            ))
        ),
        "expected MissingScriptedResponse, got: {missing_tool_err}"
    );

    // 6. Offline & schema hygiene: embedded credential fields, external URLs and unknown fields
    //    are rejected at parse time before any harness boots.
    let raw_json = std::fs::read_to_string(night_wire_scenario_path()).expect("read scenario JSON");
    let mut with_secret: Value = serde_json::from_str(&raw_json).expect("parse JSON");
    with_secret["inputs"]["tool_requests"][0]["arguments"]["api_key"] = json!("sk-live-secret");
    let secret_err = QualificationScenario::from_json_str(&with_secret.to_string())
        .expect_err("credential field in scenario must be rejected");
    assert!(
        matches!(secret_err, ScenarioError::InvalidScenario(_)),
        "expected InvalidScenario for credential field, got: {secret_err}"
    );

    let mut with_url: Value = serde_json::from_str(&raw_json).expect("parse JSON");
    with_url["inputs"]["tool_requests"][0]["arguments"]["endpoint"] =
        json!("https://api.example.test/v1/orders");
    let url_err = QualificationScenario::from_json_str(&with_url.to_string())
        .expect_err("external URL in scenario must be rejected");
    assert!(
        matches!(url_err, ScenarioError::InvalidScenario(_)),
        "expected InvalidScenario for external URL, got: {url_err}"
    );

    let mut with_unknown_field: Value = serde_json::from_str(&raw_json).expect("parse JSON");
    with_unknown_field["unexpected_top_level_key"] = json!(true);
    let unknown_err = QualificationScenario::from_json_str(&with_unknown_field.to_string())
        .expect_err("unknown top-level field must be rejected by deny_unknown_fields");
    assert!(
        matches!(unknown_err, ScenarioError::Parse(_)),
        "expected Parse error for unknown field, got: {unknown_err}"
    );
}
