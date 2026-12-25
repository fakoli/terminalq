#![forbid(unsafe_code)]

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, COOKIE, HOST, ORIGIN, SET_COOKIE};
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;
use terminalq_api::auth::AuthState;
use terminalq_api::config::Mode;
use terminalq_api::health::LiveDependencies;
use terminalq_api::server::{ServerServices, initialize_services, router_with_auth_and_services};
use terminalq_api::sse::SUBSCRIBER_QUEUE_BOUND;
use terminalq_domain::room::RoomId;
use terminalq_qualification::fixtures::{
    COLLABORATOR_PRINCIPAL, NIGHT_WIRE_ROOM_ID, OWNER_PRINCIPAL, QualificationFixture,
    SYNTHETIC_BOOTSTRAP_VALUE, SYNTHETIC_HOST, SYNTHETIC_ORIGIN, canonical_sha256,
    canonicalize_json,
};
use terminalq_qualification::harness::{
    HarnessConfig, HarnessError, IsolatedDemoHome, ParsedSseFrame, PrincipalClient,
    SseStreamHandle, SyntheticQualificationHarness, parse_sse_frame,
};
use terminalq_runtime::submission::{NIGHT_WIRE_STARTER_PROMPT, ProgressSchedule};
use tokio::sync::Notify;
use tower::ServiceExt;

const SSE_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;

/// Contract-compliant client state machine implementing `contracts/events.yaml`:
/// - monotonic snapshot application (stale snapshots never regress state)
/// - strict duplicate suppression on `room_seq` and entity IDs
/// - explicit reset handling and authorization revocation cleanup
#[derive(Debug, Clone)]
struct ConvergenceClientState {
    room_id: String,
    applied_watermark: i64,
    room_revision: u64,
    snapshot: Option<Value>,
    seen_event_seqs: BTreeSet<i64>,
    applied_events: Vec<ParsedSseFrame>,
    reset_reasons: Vec<String>,
    rejected_stale_snapshots: usize,
    ignored_duplicate_events: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum FrameApplyOutcome {
    Applied(i64),
    IgnoredDuplicate(i64),
    Heartbeat,
    ResetRequired {
        reason: String,
        snapshot_url: String,
    },
    GapDetected {
        expected: i64,
        observed: i64,
    },
}

impl ConvergenceClientState {
    fn new(room_id: impl Into<String>) -> Self {
        Self {
            room_id: room_id.into(),
            applied_watermark: 0,
            room_revision: 0,
            snapshot: None,
            seen_event_seqs: BTreeSet::new(),
            applied_events: Vec::new(),
            reset_reasons: Vec::new(),
            rejected_stale_snapshots: 0,
            ignored_duplicate_events: 0,
        }
    }

    fn cursor_header(&self) -> String {
        self.applied_watermark.to_string()
    }

    /// Applies an authoritative snapshot monotonically per `contracts/events.yaml`.
    /// Snapshots with `watermark.event_seq < applied_watermark` are discarded so
    /// out-of-order responses never regress visible state.
    fn apply_snapshot(&mut self, snapshot: Value) -> bool {
        let canonical = canonicalize_json(&snapshot);
        assert_eq!(
            canonical["room"]["room_id"].as_str(),
            Some(self.room_id.as_str()),
            "snapshot room_id must match subscribed room"
        );
        let watermark = canonical["watermark"]["event_seq"]
            .as_i64()
            .expect("snapshot missing integer watermark.event_seq");
        let revision = canonical["revision"]
            .as_u64()
            .expect("snapshot missing integer revision");

        assert_snapshot_has_no_duplicate_entities(&canonical);

        if watermark < self.applied_watermark || revision < self.room_revision {
            self.rejected_stale_snapshots += 1;
            return false;
        }

        self.applied_watermark = watermark;
        self.room_revision = revision;
        for seq in 1..=watermark {
            self.seen_event_seqs.insert(seq);
        }
        self.snapshot = Some(canonical);
        true
    }

    /// Applies one decoded SSE frame according to `contracts/events.yaml`.
    fn apply_frame(&mut self, frame: ParsedSseFrame) -> FrameApplyOutcome {
        match frame.event.as_str() {
            "heartbeat" => {
                assert_eq!(frame.id, None, "heartbeat must not carry id");
                assert_eq!(frame.data["room_id"].as_str(), Some(self.room_id.as_str()));
                FrameApplyOutcome::Heartbeat
            }
            "reset" => {
                assert_eq!(frame.id, None, "reset must not carry id");
                assert_eq!(frame.data["required"], true);
                let reason = frame.data["reason"]
                    .as_str()
                    .expect("reset missing reason")
                    .to_owned();
                let snapshot_url = frame.data["snapshot_url"]
                    .as_str()
                    .expect("reset missing snapshot_url")
                    .to_owned();
                assert_eq!(
                    snapshot_url,
                    format!("/api/v1/rooms/{}/snapshot", self.room_id),
                    "reset snapshot_url must target the authoritative room snapshot"
                );
                self.reset_reasons.push(reason.clone());
                FrameApplyOutcome::ResetRequired {
                    reason,
                    snapshot_url,
                }
            }
            _ => {
                let seq = frame.id.expect("durable frame must carry id");
                assert_eq!(frame.data["room_seq"].as_i64(), Some(seq));
                assert_eq!(frame.data["room_id"].as_str(), Some(self.room_id.as_str()));

                if seq <= self.applied_watermark || self.seen_event_seqs.contains(&seq) {
                    self.ignored_duplicate_events += 1;
                    return FrameApplyOutcome::IgnoredDuplicate(seq);
                }
                let expected = self.applied_watermark + 1;
                if seq != expected {
                    return FrameApplyOutcome::GapDetected {
                        expected,
                        observed: seq,
                    };
                }
                self.seen_event_seqs.insert(seq);
                self.applied_watermark = seq;
                self.applied_events.push(frame);
                FrameApplyOutcome::Applied(seq)
            }
        }
    }

    /// Discards cached room state on `authorization_changed` or HTTP 401/403/404.
    fn discard_on_authorization_loss(&mut self) {
        self.snapshot = None;
        self.applied_watermark = 0;
        self.room_revision = 0;
        self.seen_event_seqs.clear();
        self.applied_events.clear();
    }

    /// Canonical projection of visible room state (excluding wall-clock `generated_at` /
    /// `watermark.captured_at` differences if any, while keeping `revision`, `watermark.event_seq`,
    /// `counts`, `contributions`, `artifacts`, `evidence`, `participants`, and `filing`).
    fn canonical_view_sha256(&self) -> String {
        let snapshot = self
            .snapshot
            .as_ref()
            .expect("client must hold an applied snapshot before convergence comparison");
        canonical_snapshot_view_sha256(snapshot)
    }
}

fn canonical_snapshot_view(snapshot: &Value) -> Value {
    canonicalize_json(&json!({
        "room": snapshot["room"],
        "mode": snapshot["mode"],
        "synthetic": snapshot["synthetic"],
        "revision": snapshot["revision"],
        "watermark_event_seq": snapshot["watermark"]["event_seq"],
        "counts": snapshot["counts"],
        "participants": snapshot["participants"],
        "contributions": snapshot["contributions"],
        "artifacts": snapshot["artifacts"],
        "evidence": snapshot["evidence"],
        "filing": snapshot["filing"],
    }))
}

fn canonical_snapshot_view_sha256(snapshot: &Value) -> String {
    canonical_sha256(&canonical_snapshot_view(snapshot)).expect("hash canonical snapshot view")
}

fn assert_snapshot_has_no_duplicate_entities(snapshot: &Value) {
    let mut contribution_ids = BTreeSet::new();
    if let Some(contributions) = snapshot["contributions"].as_array() {
        for item in contributions {
            let id = item["contribution_id"]
                .as_str()
                .expect("contribution missing contribution_id");
            assert!(
                contribution_ids.insert(id.to_owned()),
                "duplicate visible contribution_id detected in snapshot: {id}"
            );
        }
        assert_eq!(
            snapshot["counts"]["contributions"].as_u64(),
            Some(contributions.len() as u64),
            "snapshot counts.contributions must equal deduplicated contributions length"
        );
    }

    let mut artifact_ids = BTreeSet::new();
    let mut dissent_ids = BTreeSet::new();
    if let Some(artifacts) = snapshot["artifacts"].as_array() {
        for artifact in artifacts {
            let id = artifact["artifact_id"]
                .as_str()
                .expect("artifact missing artifact_id");
            assert!(
                artifact_ids.insert(id.to_owned()),
                "duplicate visible artifact_id detected in snapshot: {id}"
            );
            if let Some(dissent) = artifact["dissent"].as_array() {
                for item in dissent {
                    if let Some(dissent_id) = item["dissent_id"].as_str() {
                        assert!(
                            dissent_ids.insert(dissent_id.to_owned()),
                            "duplicate visible dissent_id detected in snapshot: {dissent_id}"
                        );
                    }
                }
            }
        }
    }

    let mut evidence_ids = BTreeSet::new();
    if let Some(evidence) = snapshot["evidence"].as_array() {
        for item in evidence {
            let id = item["evidence_id"]
                .as_str()
                .expect("evidence missing evidence_id");
            assert!(
                evidence_ids.insert(id.to_owned()),
                "duplicate visible evidence_id detected in snapshot: {id}"
            );
        }
        assert_eq!(
            snapshot["counts"]["evidence_items"].as_u64(),
            Some(evidence.len() as u64),
            "snapshot counts.evidence_items must equal deduplicated evidence length"
        );
    }
}

async fn next_non_heartbeat_frame(
    stream: &mut SseStreamHandle,
    timeout: Duration,
) -> Result<ParsedSseFrame, HarnessError> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(HarnessError::Timeout(
                "timed out waiting for non-heartbeat SSE frame".to_owned(),
            ));
        }
        let frame = stream.next_frame(remaining).await?;
        if frame.event != "heartbeat" {
            return Ok(frame);
        }
    }
}

async fn assert_stream_closed(stream: &mut SseStreamHandle, timeout: Duration) {
    let result = stream.next_frame(timeout).await;
    match result {
        Err(HarnessError::Sse(detail)) if detail.contains("closed") => {}
        other => panic!("expected SSE stream to close after reset, got {other:?}"),
    }
}

async fn wait_for_dispatch_cursor(
    pool: &sqlx::SqlitePool,
    room_id: &str,
    expected_sequence: i64,
    timeout: Duration,
) {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let cursor: i64 = sqlx::query_scalar(
            "SELECT COALESCE(\
                 (SELECT last_dispatched_sequence FROM event_dispatch_cursors WHERE room_id = ?), 0\
             )",
        )
        .bind(room_id)
        .fetch_one(pool)
        .await
        .expect("read event_dispatch_cursors");
        if cursor >= expected_sequence {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for event_dispatch_cursors[{room_id}] to reach {expected_sequence} (stuck at {cursor})"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn submit_ok(
    client: &PrincipalClient,
    idempotency_key: &str,
    expected_revision: Option<u64>,
) -> Value {
    let response = client
        .submit_night_wire(
            NIGHT_WIRE_ROOM_ID,
            NIGHT_WIRE_STARTER_PROMPT,
            idempotency_key,
            expected_revision,
        )
        .await
        .expect("Night Wire submission request");
    assert_eq!(
        response.status,
        StatusCode::OK,
        "submission {idempotency_key} failed: {}",
        response.body
    );
    response.body
}

async fn fetch_snapshot_ok(client: &PrincipalClient, room_id: &str) -> Value {
    let response = client
        .get_room_snapshot(room_id)
        .await
        .expect("room snapshot request");
    assert_eq!(
        response.status,
        StatusCode::OK,
        "snapshot for {room_id} failed: {}",
        response.body
    );
    response.body
}

/// 1. Disconnection, duplicate delivery, stale out-of-order snapshot responses,
///    and polling-only fallback all converge to the identical canonical room
///    state with zero duplicate visible messages or state regressions.
#[tokio::test]
async fn disconnection_duplicate_delivery_and_polling_fallback_converge_without_duplicates() {
    let fixture = QualificationFixture::night_wire_default().expect("default fixture");
    let harness = SyntheticQualificationHarness::boot(&fixture, HarnessConfig::default())
        .await
        .expect("boot isolated qualification harness");
    let owner = harness
        .authenticated_client(OWNER_PRINCIPAL)
        .await
        .expect("bootstrap owner");
    let collaborator = harness
        .authenticated_client(COLLABORATOR_PRINCIPAL)
        .await
        .expect("bootstrap collaborator");

    // Client A: continuous live SSE subscriber.
    let mut continuous_state = ConvergenceClientState::new(NIGHT_WIRE_ROOM_ID);
    let initial_snapshot = fetch_snapshot_ok(&owner, NIGHT_WIRE_ROOM_ID).await;
    assert!(continuous_state.apply_snapshot(initial_snapshot.clone()));
    assert_eq!(continuous_state.applied_watermark, 0);
    let mut continuous_sse = owner
        .open_sse_stream(NIGHT_WIRE_ROOM_ID, Some(&continuous_state.cursor_header()))
        .await
        .expect("open continuous SSE stream");

    // Client B: disconnects mid-stream, reconnects with overlapping cursor,
    // receives duplicate frames and an out-of-order stale snapshot.
    let mut reconnecting_state = ConvergenceClientState::new(NIGHT_WIRE_ROOM_ID);
    assert!(reconnecting_state.apply_snapshot(initial_snapshot.clone()));
    let mut interrupted_sse = collaborator
        .open_sse_stream(
            NIGHT_WIRE_ROOM_ID,
            Some(&reconnecting_state.cursor_header()),
        )
        .await
        .expect("open interrupted SSE stream");

    // Client C: polling-only fallback that later resumes SSE from polled watermark.
    let mut polling_state = ConvergenceClientState::new(NIGHT_WIRE_ROOM_ID);
    assert!(polling_state.apply_snapshot(initial_snapshot.clone()));

    // Submission 1 commits events 1..=12 (revision 5).
    let sub1 = submit_ok(&owner, "qual-conv-0001", Some(0)).await;
    assert_eq!(sub1["status"], "filed");
    assert_eq!(sub1["revision"], 5);

    // Client B reads only events 1..=5 then abruptly disconnects.
    let partial_frames = interrupted_sse
        .collect_domain_events(5, SSE_TIMEOUT)
        .await
        .expect("read partial live frames 1..=5");
    for frame in &partial_frames {
        assert!(matches!(
            reconnecting_state.apply_frame(frame.clone()),
            FrameApplyOutcome::Applied(_)
        ));
    }
    assert_eq!(reconnecting_state.applied_watermark, 5);
    drop(interrupted_sse);

    // Client C polls snapshot at watermark 12 twice (duplicate poll must be idempotent).
    let polled_12 = fetch_snapshot_ok(&collaborator, NIGHT_WIRE_ROOM_ID).await;
    assert_eq!(polled_12["watermark"]["event_seq"], 12);
    assert!(polling_state.apply_snapshot(polled_12.clone()));
    assert!(polling_state.apply_snapshot(polled_12.clone()));
    assert_eq!(polling_state.applied_watermark, 12);

    // Submission 2 commits events 13..=24 (revision 10) while Client B is offline.
    let sub2 = submit_ok(&owner, "qual-conv-0002", Some(5)).await;
    assert_eq!(sub2["status"], "filed");
    assert_eq!(sub2["revision"], 10);

    // Client A drains all 24 live events continuously.
    let live_24 = continuous_sse
        .collect_domain_events(24, SSE_TIMEOUT)
        .await
        .expect("continuous client receives 1..=24");
    for frame in live_24 {
        assert!(matches!(
            continuous_state.apply_frame(frame),
            FrameApplyOutcome::Applied(_)
        ));
    }
    assert_eq!(continuous_state.applied_watermark, 24);
    assert!(continuous_state.apply_snapshot(fetch_snapshot_ok(&owner, NIGHT_WIRE_ROOM_ID).await));

    // Client B reconnects with an overlapping Last-Event-ID=3 (re-delivering 4 and 5)
    // and receives 4..=24. Duplicate frames 4 and 5 must be suppressed without duplication.
    let mut replayed_sse = collaborator
        .open_sse_stream(NIGHT_WIRE_ROOM_ID, Some("3"))
        .await
        .expect("reconnect with overlapping cursor 3");
    let replayed_frames = replayed_sse
        .collect_domain_events(21, SSE_TIMEOUT)
        .await
        .expect("receive replayed events 4..=24");
    assert_eq!(replayed_frames.first().and_then(|f| f.id), Some(4));
    assert_eq!(replayed_frames.last().and_then(|f| f.id), Some(24));

    for frame in &replayed_frames {
        let outcome = reconnecting_state.apply_frame(frame.clone());
        if frame.id.expect("seq") <= 5 {
            assert!(matches!(outcome, FrameApplyOutcome::IgnoredDuplicate(_)));
        } else {
            assert!(matches!(outcome, FrameApplyOutcome::Applied(_)));
        }
    }
    // Explicitly feed an extra duplicate of event 24 to verify duplicate suppression at head.
    assert_eq!(
        reconnecting_state.apply_frame(replayed_frames.last().expect("event 24").clone()),
        FrameApplyOutcome::IgnoredDuplicate(24)
    );
    assert_eq!(reconnecting_state.ignored_duplicate_events, 3);
    assert_eq!(reconnecting_state.applied_watermark, 24);

    // Refresh authoritative snapshot for Client B, then feed a stale out-of-order snapshot
    // (watermark 12 and watermark 0) — must be rejected without regressing state.
    let snap_24 = fetch_snapshot_ok(&collaborator, NIGHT_WIRE_ROOM_ID).await;
    assert!(reconnecting_state.apply_snapshot(snap_24.clone()));
    assert!(
        !reconnecting_state.apply_snapshot(polled_12),
        "stale snapshot (watermark 12) must not regress applied watermark 24"
    );
    assert!(
        !reconnecting_state.apply_snapshot(initial_snapshot),
        "stale initial snapshot (watermark 0) must not regress applied watermark 24"
    );
    assert_eq!(reconnecting_state.rejected_stale_snapshots, 2);
    assert_eq!(reconnecting_state.applied_watermark, 24);
    assert_eq!(reconnecting_state.room_revision, 10);

    // Client C polls snapshot at watermark 24, then transitions from polling fallback
    // back to live SSE using Last-Event-ID = snapshot.watermark.event_seq (24).
    assert!(polling_state.apply_snapshot(snap_24));
    assert_eq!(polling_state.applied_watermark, 24);
    let mut resumed_from_poll_sse = collaborator
        .open_sse_stream(NIGHT_WIRE_ROOM_ID, Some(&polling_state.cursor_header()))
        .await
        .expect("resume SSE from polled watermark 24");

    // Submission 3 commits events 25..=36 (revision 15).
    let sub3 = submit_ok(&owner, "qual-conv-0003", Some(10)).await;
    assert_eq!(sub3["status"], "filed");
    assert_eq!(sub3["revision"], 15);

    for (client_name, stream, state, http_client) in [
        (
            "continuous",
            &mut continuous_sse,
            &mut continuous_state,
            &owner,
        ),
        (
            "reconnecting",
            &mut replayed_sse,
            &mut reconnecting_state,
            &collaborator,
        ),
        (
            "polling_then_resumed",
            &mut resumed_from_poll_sse,
            &mut polling_state,
            &collaborator,
        ),
    ] {
        let tail = stream
            .collect_domain_events(12, SSE_TIMEOUT)
            .await
            .unwrap_or_else(|err| panic!("{client_name} failed to collect tail 25..=36: {err}"));
        assert_eq!(
            tail.iter().map(|f| f.id).collect::<Vec<_>>(),
            (25_i64..=36).map(Some).collect::<Vec<_>>()
        );
        for frame in tail {
            assert!(matches!(
                state.apply_frame(frame),
                FrameApplyOutcome::Applied(_)
            ));
        }
        assert!(state.apply_snapshot(fetch_snapshot_ok(http_client, NIGHT_WIRE_ROOM_ID).await));
        assert_eq!(state.applied_watermark, 36);
        assert_eq!(state.room_revision, 15);
    }

    // All three independent paths must converge to the exact same canonical view SHA-256
    // and match durable SQLite state 1:1.
    let durable = harness
        .durable_event_envelopes(NIGHT_WIRE_ROOM_ID)
        .await
        .expect("durable events");
    assert_eq!(durable.len(), 36);

    let sha_continuous = continuous_state.canonical_view_sha256();
    let sha_reconnecting = reconnecting_state.canonical_view_sha256();
    let sha_polling = polling_state.canonical_view_sha256();
    assert_eq!(sha_continuous, sha_reconnecting);
    assert_eq!(sha_continuous, sha_polling);
    assert_eq!(
        continuous_state.snapshot.as_ref().expect("snapshot")["counts"]["dispatches"],
        3
    );

    drop(continuous_sse);
    drop(replayed_sse);
    drop(resumed_from_poll_sse);
    drop(owner);
    drop(collaborator);
    harness.shutdown().await.expect("shutdown harness");
}

/// 2. Sequence gaps (cursor ahead of store, huge decimal cursor, internal missing
///    durable event) and retention expiry (`replay_expired`) emit contract-valid
///    `reset` frames, close the stream, and converge cleanly after authoritative
///    snapshot fetch + `Last-Event-ID` resume.
#[tokio::test]
async fn sequence_gap_and_retention_expiry_emit_reset_and_converge_via_snapshot_and_resume() {
    // --- Part A: Cursor ahead of store (`sequence_gap`) ---
    {
        let fixture = QualificationFixture::night_wire_default().expect("default fixture");
        let harness = SyntheticQualificationHarness::boot(&fixture, HarnessConfig::default())
            .await
            .expect("boot ahead-cursor harness");
        let owner = harness
            .authenticated_client(OWNER_PRINCIPAL)
            .await
            .expect("bootstrap owner");

        submit_ok(&owner, "qual-ahead-0001", Some(0)).await;

        for ahead_cursor in ["99", "9223372036854775808"] {
            let mut stream = owner
                .open_sse_stream(NIGHT_WIRE_ROOM_ID, Some(ahead_cursor))
                .await
                .expect("ahead cursor opens SSE reset stream");
            let frame = next_non_heartbeat_frame(&mut stream, SSE_TIMEOUT)
                .await
                .expect("receive sequence_gap reset");
            let mut state = ConvergenceClientState::new(NIGHT_WIRE_ROOM_ID);
            assert_eq!(
                state.apply_frame(frame),
                FrameApplyOutcome::ResetRequired {
                    reason: "sequence_gap".to_owned(),
                    snapshot_url: format!("/api/v1/rooms/{NIGHT_WIRE_ROOM_ID}/snapshot"),
                }
            );
            assert_stream_closed(&mut stream, SSE_TIMEOUT).await;
        }

        // Recover via authoritative snapshot, then resume SSE and observe submission 2.
        let mut recovered = ConvergenceClientState::new(NIGHT_WIRE_ROOM_ID);
        assert!(recovered.apply_snapshot(fetch_snapshot_ok(&owner, NIGHT_WIRE_ROOM_ID).await));
        assert_eq!(recovered.applied_watermark, 12);

        let mut resumed = owner
            .open_sse_stream(NIGHT_WIRE_ROOM_ID, Some(&recovered.cursor_header()))
            .await
            .expect("resume SSE from snapshot watermark 12");
        submit_ok(&owner, "qual-ahead-0002", Some(5)).await;
        let frames = resumed
            .collect_domain_events(12, SSE_TIMEOUT)
            .await
            .expect("receive 13..=24 after sequence_gap recovery");
        assert_eq!(
            frames.iter().map(|f| f.id).collect::<Vec<_>>(),
            (13_i64..=24).map(Some).collect::<Vec<_>>()
        );
        for frame in frames {
            assert!(matches!(
                recovered.apply_frame(frame),
                FrameApplyOutcome::Applied(_)
            ));
        }
        let polled = fetch_snapshot_ok(&owner, NIGHT_WIRE_ROOM_ID).await;
        assert!(recovered.apply_snapshot(polled.clone()));
        assert_eq!(
            recovered.canonical_view_sha256(),
            canonical_snapshot_view_sha256(&polled)
        );
        assert_eq!(recovered.applied_watermark, 24);

        drop(resumed);
        drop(owner);
        harness.shutdown().await.expect("shutdown ahead harness");
    }

    // --- Part B: Missing internal event (`sequence_gap`) ---
    {
        let fixture = QualificationFixture::night_wire_default().expect("default fixture");
        let harness = SyntheticQualificationHarness::boot(&fixture, HarnessConfig::default())
            .await
            .expect("boot internal-gap harness");
        let owner = harness
            .authenticated_client(OWNER_PRINCIPAL)
            .await
            .expect("bootstrap owner");

        submit_ok(&owner, "qual-gap-0001", Some(0)).await;
        wait_for_dispatch_cursor(harness.pool(), NIGHT_WIRE_ROOM_ID, 12, SSE_TIMEOUT).await;

        // Simulate a missing durable event in the middle of the retained window.
        let deleted =
            sqlx::query("DELETE FROM durable_events WHERE room_id = ? AND room_sequence = 6")
                .bind(NIGHT_WIRE_ROOM_ID)
                .execute(harness.pool())
                .await
                .expect("delete sequence 6 to induce internal gap");
        assert_eq!(deleted.rows_affected(), 1);

        let mut gap_stream = owner
            .open_sse_stream(NIGHT_WIRE_ROOM_ID, Some("3"))
            .await
            .expect("open SSE across internal gap");
        let mut client_state = ConvergenceClientState::new(NIGHT_WIRE_ROOM_ID);
        let mut saw_gap_reset = false;
        for _ in 0..8 {
            let frame = next_non_heartbeat_frame(&mut gap_stream, SSE_TIMEOUT)
                .await
                .expect("read frame until sequence_gap reset");
            match client_state.apply_frame(frame) {
                FrameApplyOutcome::ResetRequired {
                    reason,
                    snapshot_url,
                } => {
                    assert_eq!(reason, "sequence_gap");
                    assert_eq!(
                        snapshot_url,
                        format!("/api/v1/rooms/{NIGHT_WIRE_ROOM_ID}/snapshot")
                    );
                    saw_gap_reset = true;
                    break;
                }
                FrameApplyOutcome::Applied(_) | FrameApplyOutcome::GapDetected { .. } => {}
                other => panic!("unexpected frame outcome during internal gap: {other:?}"),
            }
        }
        assert!(
            saw_gap_reset,
            "missing event sequence 6 must trigger a sequence_gap reset"
        );
        assert_stream_closed(&mut gap_stream, SSE_TIMEOUT).await;

        // Fetch authoritative snapshot at watermark 12, then resume and commit submission 2.
        let snap_12 = fetch_snapshot_ok(&owner, NIGHT_WIRE_ROOM_ID).await;
        assert_eq!(snap_12["watermark"]["event_seq"], 12);
        assert!(client_state.apply_snapshot(snap_12));

        let mut resumed = owner
            .open_sse_stream(NIGHT_WIRE_ROOM_ID, Some(&client_state.cursor_header()))
            .await
            .expect("resume SSE from watermark 12 after internal gap");
        submit_ok(&owner, "qual-gap-0002", Some(5)).await;
        let tail = resumed
            .collect_domain_events(12, SSE_TIMEOUT)
            .await
            .expect("receive 13..=24 after internal gap recovery");
        assert_eq!(
            tail.iter().map(|f| f.id).collect::<Vec<_>>(),
            (13_i64..=24).map(Some).collect::<Vec<_>>()
        );
        for frame in tail {
            assert!(matches!(
                client_state.apply_frame(frame),
                FrameApplyOutcome::Applied(_)
            ));
        }
        let polled = fetch_snapshot_ok(&owner, NIGHT_WIRE_ROOM_ID).await;
        assert!(client_state.apply_snapshot(polled.clone()));
        assert_eq!(
            client_state.canonical_view_sha256(),
            canonical_snapshot_view_sha256(&polled)
        );
        assert_eq!(client_state.applied_watermark, 24);

        drop(resumed);
        drop(owner);
        harness.shutdown().await.expect("shutdown gap harness");
    }

    // --- Part C: Retention expiry (`replay_expired`) ---
    {
        let fixture = QualificationFixture::night_wire_default().expect("default fixture");
        let harness = SyntheticQualificationHarness::boot(&fixture, HarnessConfig::default())
            .await
            .expect("boot retention-expiry harness");
        let owner = harness
            .authenticated_client(OWNER_PRINCIPAL)
            .await
            .expect("bootstrap owner");

        submit_ok(&owner, "qual-expiry-0001", Some(0)).await;
        wait_for_dispatch_cursor(harness.pool(), NIGHT_WIRE_ROOM_ID, 12, SSE_TIMEOUT).await;

        // Prune oldest retained events (1..=4) to simulate retention expiry.
        let pruned =
            sqlx::query("DELETE FROM durable_events WHERE room_id = ? AND room_sequence <= 4")
                .bind(NIGHT_WIRE_ROOM_ID)
                .execute(harness.pool())
                .await
                .expect("prune oldest retained events");
        assert_eq!(pruned.rows_affected(), 4);

        // Both missing cursor (None) and stale expired cursor (Last-Event-ID: 2)
        // must emit reset(replay_expired) before any live event and close.
        for expired_cursor in [None, Some("0"), Some("2")] {
            let mut stream = owner
                .open_sse_stream(NIGHT_WIRE_ROOM_ID, expired_cursor)
                .await
                .expect("expired cursor opens reset stream");
            let frame = next_non_heartbeat_frame(&mut stream, SSE_TIMEOUT)
                .await
                .expect("receive replay_expired reset");
            let mut state = ConvergenceClientState::new(NIGHT_WIRE_ROOM_ID);
            assert_eq!(
                state.apply_frame(frame),
                FrameApplyOutcome::ResetRequired {
                    reason: "replay_expired".to_owned(),
                    snapshot_url: format!("/api/v1/rooms/{NIGHT_WIRE_ROOM_ID}/snapshot"),
                }
            );
            assert_stream_closed(&mut stream, SSE_TIMEOUT).await;
        }

        // Recover via authoritative snapshot at watermark 12, resume SSE with
        // Last-Event-ID: 12, commit submission 2 (13..=24), and converge with polling.
        let mut recovered = ConvergenceClientState::new(NIGHT_WIRE_ROOM_ID);
        let snap_12 = fetch_snapshot_ok(&owner, NIGHT_WIRE_ROOM_ID).await;
        assert_eq!(snap_12["watermark"]["event_seq"], 12);
        assert!(recovered.apply_snapshot(snap_12));

        let mut resumed = owner
            .open_sse_stream(NIGHT_WIRE_ROOM_ID, Some(&recovered.cursor_header()))
            .await
            .expect("resume SSE from watermark 12 after retention expiry");
        submit_ok(&owner, "qual-expiry-0002", Some(5)).await;
        let tail = resumed
            .collect_domain_events(12, SSE_TIMEOUT)
            .await
            .expect("receive 13..=24 after retention expiry recovery");
        assert_eq!(
            tail.iter().map(|f| f.id).collect::<Vec<_>>(),
            (13_i64..=24).map(Some).collect::<Vec<_>>()
        );
        for frame in tail {
            assert!(matches!(
                recovered.apply_frame(frame),
                FrameApplyOutcome::Applied(_)
            ));
        }
        let polled = fetch_snapshot_ok(&owner, NIGHT_WIRE_ROOM_ID).await;
        assert!(recovered.apply_snapshot(polled.clone()));
        assert_eq!(
            recovered.canonical_view_sha256(),
            canonical_snapshot_view_sha256(&polled)
        );
        assert_eq!(recovered.applied_watermark, 24);
        assert_eq!(polled["counts"]["dispatches"], 2);

        drop(resumed);
        drop(owner);
        harness.shutdown().await.expect("shutdown expiry harness");
    }
}

/// 3. Bounded subscriber queue overflow (`SUBSCRIBER_QUEUE_BOUND = 64`) never
///    blocks writers or healthy subscribers, resets the lagging stream (and any
///    unobserved reconnect with a stale cursor) with `reason = "queue_overflow"`,
///    and converges cleanly after fetching the authoritative snapshot and
///    resuming from `snapshot.watermark.event_seq` even when newer commits arrive.
#[tokio::test]
async fn queue_overflow_resets_slow_subscriber_without_blocking_writers_and_converges_after_snapshot()
 {
    assert_eq!(SUBSCRIBER_QUEUE_BOUND, 64);

    let fixture = QualificationFixture::night_wire_default().expect("default fixture");
    let harness = SyntheticQualificationHarness::boot(&fixture, HarnessConfig::default())
        .await
        .expect("boot overflow harness");
    let owner = harness
        .authenticated_client(OWNER_PRINCIPAL)
        .await
        .expect("bootstrap owner");
    let collaborator = harness
        .authenticated_client(COLLABORATOR_PRINCIPAL)
        .await
        .expect("bootstrap collaborator");

    // Fast subscriber actively drains every live event on a background task.
    let mut fast_stream = owner
        .open_sse_stream(NIGHT_WIRE_ROOM_ID, Some("0"))
        .await
        .expect("open fast subscriber stream");
    let fast_drain = tokio::spawn(async move {
        let frames = fast_stream
            .collect_domain_events(72, Duration::from_secs(10))
            .await
            .expect("fast subscriber receives all 72 events without overflow");
        (fast_stream, frames)
    });

    // Slow subscriber #1 (owner) stays open without reading so its bounded 64-slot
    // queue overflows and receives reset(queue_overflow) directly.
    let mut slow_observed_stream = owner
        .open_sse_stream(NIGHT_WIRE_ROOM_ID, Some("0"))
        .await
        .expect("open slow observed subscriber stream");

    // Slow subscriber #2 (collaborator) also stays unread and will be dropped
    // before reading, verifying that pending overflow persists across reconnects
    // until a snapshot watermark at/above the overflow floor is presented.
    let slow_unobserved_stream = collaborator
        .open_sse_stream(NIGHT_WIRE_ROOM_ID, Some("0"))
        .await
        .expect("open slow unobserved subscriber stream");

    // Commit 6 Night Wire submissions = 72 durable events (> SUBSCRIBER_QUEUE_BOUND = 64).
    // Writers must never block despite two stalled subscribers.
    for index in 1..=6_u64 {
        let expected_rev = (index - 1) * 5;
        let result = submit_ok(
            &owner,
            &format!("qual-overflow-{index:04}"),
            Some(expected_rev),
        )
        .await;
        assert_eq!(result["status"], "filed");
        assert_eq!(result["revision"], index * 5);
    }

    // Fast subscriber received all 1..=72 in strict order with zero resets.
    let (mut fast_stream, fast_frames) = fast_drain.await.expect("fast drain joins");
    assert_eq!(
        fast_frames.iter().map(|f| f.id).collect::<Vec<_>>(),
        (1_i64..=72).map(Some).collect::<Vec<_>>()
    );
    let mut fast_state = ConvergenceClientState::new(NIGHT_WIRE_ROOM_ID);
    for frame in fast_frames {
        assert!(matches!(
            fast_state.apply_frame(frame),
            FrameApplyOutcome::Applied(_)
        ));
    }
    assert_eq!(fast_state.applied_watermark, 72);

    // Slow subscriber #1 receives reset(queue_overflow) and closes cleanly.
    let mut observed_overflow_reset = false;
    for _ in 0..=SUBSCRIBER_QUEUE_BOUND + 4 {
        let frame = next_non_heartbeat_frame(&mut slow_observed_stream, SSE_TIMEOUT)
            .await
            .expect("drain slow stream until queue_overflow reset");
        if frame.event == "reset" {
            assert_eq!(frame.id, None);
            assert_eq!(frame.data["required"], true);
            assert_eq!(frame.data["reason"], "queue_overflow");
            assert_eq!(
                frame.data["snapshot_url"],
                format!("/api/v1/rooms/{NIGHT_WIRE_ROOM_ID}/snapshot")
            );
            observed_overflow_reset = true;
            break;
        }
    }
    assert!(
        observed_overflow_reset,
        "lagging subscriber must receive reset(queue_overflow)"
    );
    assert_stream_closed(&mut slow_observed_stream, SSE_TIMEOUT).await;
    drop(slow_observed_stream);

    // Slow subscriber #2 drops without reading its reset. Reconnecting with a stale
    // cursor (Last-Event-ID: 0) must still emit reset(queue_overflow) before any live event.
    drop(slow_unobserved_stream);
    let mut stale_reconnect = collaborator
        .open_sse_stream(NIGHT_WIRE_ROOM_ID, Some("0"))
        .await
        .expect("stale reconnect opens reset stream");
    let pending_reset = next_non_heartbeat_frame(&mut stale_reconnect, SSE_TIMEOUT)
        .await
        .expect("receive pending queue_overflow reset");
    let mut collab_state = ConvergenceClientState::new(NIGHT_WIRE_ROOM_ID);
    assert_eq!(
        collab_state.apply_frame(pending_reset),
        FrameApplyOutcome::ResetRequired {
            reason: "queue_overflow".to_owned(),
            snapshot_url: format!("/api/v1/rooms/{NIGHT_WIRE_ROOM_ID}/snapshot"),
        }
    );
    assert_stream_closed(&mut stale_reconnect, SSE_TIMEOUT).await;
    drop(stale_reconnect);

    // Collaborator fetches authoritative snapshot (watermark 72, revision 30).
    let snapshot_72 = fetch_snapshot_ok(&collaborator, NIGHT_WIRE_ROOM_ID).await;
    assert_eq!(snapshot_72["watermark"]["event_seq"], 72);
    assert_eq!(snapshot_72["revision"], 30);
    assert!(collab_state.apply_snapshot(snapshot_72));

    // Commit a 7th submission (73..=84) AFTER the snapshot was read and BEFORE
    // collaborator reconnects. Presenting Last-Event-ID: 72 must acknowledge the
    // overflow recovery floor and replay strictly 73..=84 without another reset.
    let sub7 = submit_ok(&owner, "qual-overflow-0007", Some(30)).await;
    assert_eq!(sub7["revision"], 35);

    let mut collab_resumed = collaborator
        .open_sse_stream(NIGHT_WIRE_ROOM_ID, Some(&collab_state.cursor_header()))
        .await
        .expect("reconnect with snapshot watermark 72 acknowledges overflow");
    let collab_tail = collab_resumed
        .collect_domain_events(12, SSE_TIMEOUT)
        .await
        .expect("replay strictly 73..=84 after overflow recovery");
    assert_eq!(
        collab_tail.iter().map(|f| f.id).collect::<Vec<_>>(),
        (73_i64..=84).map(Some).collect::<Vec<_>>()
    );
    for frame in collab_tail {
        assert!(matches!(
            collab_state.apply_frame(frame),
            FrameApplyOutcome::Applied(_)
        ));
    }

    let fast_tail = fast_stream
        .collect_domain_events(12, SSE_TIMEOUT)
        .await
        .expect("fast subscriber receives 73..=84 live");
    assert_eq!(
        fast_tail.iter().map(|f| f.id).collect::<Vec<_>>(),
        (73_i64..=84).map(Some).collect::<Vec<_>>()
    );
    for frame in fast_tail {
        assert!(matches!(
            fast_state.apply_frame(frame),
            FrameApplyOutcome::Applied(_)
        ));
    }

    // Polling-only client fetches final snapshot at watermark 84.
    let final_owner_snap = fetch_snapshot_ok(&owner, NIGHT_WIRE_ROOM_ID).await;
    let final_collab_snap = fetch_snapshot_ok(&collaborator, NIGHT_WIRE_ROOM_ID).await;
    assert!(fast_state.apply_snapshot(final_owner_snap.clone()));
    assert!(collab_state.apply_snapshot(final_collab_snap.clone()));

    let mut polling_only = ConvergenceClientState::new(NIGHT_WIRE_ROOM_ID);
    assert!(polling_only.apply_snapshot(final_owner_snap));

    assert_eq!(fast_state.applied_watermark, 84);
    assert_eq!(collab_state.applied_watermark, 84);
    assert_eq!(polling_only.applied_watermark, 84);
    assert_eq!(
        fast_state.canonical_view_sha256(),
        collab_state.canonical_view_sha256()
    );
    assert_eq!(
        fast_state.canonical_view_sha256(),
        polling_only.canonical_view_sha256()
    );
    assert_eq!(
        polling_only.snapshot.as_ref().expect("snapshot")["counts"]["dispatches"],
        7
    );

    drop(fast_stream);
    drop(collab_resumed);
    drop(owner);
    drop(collaborator);
    harness.shutdown().await.expect("shutdown overflow harness");
}

struct RestartableInstance {
    router: Router,
    services: ServerServices,
    cookie: String,
}

impl RestartableInstance {
    async fn boot(
        home: &IsolatedDemoHome,
        bootstrap_secret: &str,
        progress_schedule: ProgressSchedule,
    ) -> Self {
        let prepared = initialize_services(home.config())
            .await
            .expect("initialize production services over persistent demo store");
        let services = prepared
            .start_dispatcher()
            .with_progress_schedule(progress_schedule);
        let auth = AuthState::from_bootstrap_secret_for_principal(
            bootstrap_secret,
            Mode::Synthetic,
            OWNER_PRINCIPAL.session_principal(),
        );
        let router = router_with_auth_and_services(
            home.config().clone(),
            LiveDependencies::default(),
            auth,
            services.clone(),
        );
        let bootstrap_req = Request::builder()
            .method(Method::POST)
            .uri("/api/v1/session/bootstrap")
            .header(HOST, SYNTHETIC_HOST)
            .header(ORIGIN, SYNTHETIC_ORIGIN)
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(
                serde_json::to_vec(&json!({ "secret": bootstrap_secret })).expect("encode"),
            ))
            .expect("bootstrap request");
        let bootstrap_resp = router
            .clone()
            .oneshot(bootstrap_req)
            .await
            .expect("bootstrap dispatch");
        assert_eq!(bootstrap_resp.status(), StatusCode::OK);
        let cookie = bootstrap_resp
            .headers()
            .get(SET_COOKIE)
            .expect("Set-Cookie header")
            .to_str()
            .expect("ASCII cookie")
            .split(';')
            .next()
            .expect("cookie pair")
            .to_owned();
        Self {
            router,
            services,
            cookie,
        }
    }

    async fn request_json(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
        cookie_override: Option<&str>,
    ) -> (StatusCode, Value) {
        let mut builder = Request::builder()
            .method(method.clone())
            .uri(path)
            .header(HOST, SYNTHETIC_HOST)
            .header(COOKIE, cookie_override.unwrap_or(&self.cookie));
        if method != Method::GET {
            builder = builder.header(ORIGIN, SYNTHETIC_ORIGIN);
        }
        let req = match body {
            Some(payload) => builder
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&payload).expect("encode")))
                .expect("request"),
            None => builder.body(Body::empty()).expect("request"),
        };
        let resp = self.router.clone().oneshot(req).await.expect("dispatch");
        let status = resp.status();
        let bytes = to_bytes(resp.into_body(), MAX_BODY_BYTES)
            .await
            .expect("read body");
        let parsed: Value = serde_json::from_slice(&bytes).expect("valid JSON");
        (status, parsed)
    }

    async fn open_sse_body(&self, room_id: &str, last_event_id: Option<&str>) -> Body {
        let mut builder = Request::builder()
            .method(Method::GET)
            .uri(format!("/api/v1/rooms/{room_id}/events"))
            .header(HOST, SYNTHETIC_HOST)
            .header(COOKIE, &self.cookie);
        if let Some(cursor) = last_event_id {
            builder = builder.header("Last-Event-ID", cursor);
        }
        let resp = self
            .router
            .clone()
            .oneshot(builder.body(Body::empty()).expect("SSE request"))
            .await
            .expect("SSE dispatch");
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers()
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("text/event-stream")
        );
        assert_eq!(
            resp.headers()
                .get(CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
        resp.into_body()
    }
}

async fn collect_domain_events_from_body(
    body: &mut Body,
    buffer: &mut String,
    count: usize,
    timeout: Duration,
) -> Vec<ParsedSseFrame> {
    let deadline = tokio::time::Instant::now() + timeout;
    let mut events = Vec::with_capacity(count);
    while events.len() < count {
        while let Some(pos) = buffer.find("\n\n") {
            let block = buffer[..pos].to_owned();
            buffer.drain(..pos + 2);
            if let Some(frame) = parse_sse_frame(&block).expect("valid SSE frame") {
                if frame.event != "heartbeat" {
                    events.push(frame);
                    if events.len() == count {
                        return events;
                    }
                }
            }
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(
            !remaining.is_zero(),
            "timed out waiting for SSE frames ({}/{})",
            events.len(),
            count
        );
        let next = tokio::time::timeout(remaining, body.frame())
            .await
            .expect("SSE body frame within timeout")
            .expect("SSE body did not end prematurely")
            .expect("SSE frame ok");
        if let Ok(bytes) = next.into_data() {
            buffer.push_str(std::str::from_utf8(&bytes).expect("UTF-8 SSE chunk"));
        }
    }
    events
}

/// 4. Process interruption mid-flight (during gated staged progress) followed by
///    server restart over the same on-disk SQLite store reconciles orphaned
///    progress once, rejects pre-restart session cookies, and converges
///    authoritative snapshots, `Last-Event-ID` replay, idempotent retry, and
///    polling fallback with zero duplicate visible messages or actions.
#[tokio::test]
async fn process_interruption_and_restart_converges_snapshot_replay_and_polling_without_duplicates()
{
    let home = IsolatedDemoHome::create().expect("create isolated persistent demo home");
    let gate = Arc::new(Notify::new());

    // --- Process #1: boot with gated progress schedule ---
    let process1 = RestartableInstance::boot(
        &home,
        SYNTHETIC_BOOTSTRAP_VALUE,
        ProgressSchedule::Gate(Arc::clone(&gate)),
    )
    .await;
    let old_cookie = process1.cookie.clone();

    let mut sse_body1 = process1.open_sse_body(NIGHT_WIRE_ROOM_ID, Some("0")).await;
    let mut sse_buf1 = String::new();

    // Submission 1 completes cleanly before interruption (events 1..=12, revision 5).
    let router1 = process1.router.clone();
    let cookie1 = process1.cookie.clone();
    let sub1_task = tokio::spawn(async move {
        let req = Request::builder()
            .method(Method::POST)
            .uri(format!("/api/v1/rooms/{NIGHT_WIRE_ROOM_ID}/submissions"))
            .header(HOST, SYNTHETIC_HOST)
            .header(ORIGIN, SYNTHETIC_ORIGIN)
            .header(COOKIE, cookie1)
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(
                serde_json::to_vec(&json!({
                    "prompt": NIGHT_WIRE_STARTER_PROMPT,
                    "idempotency_key": "qual-restart:0001",
                    "expected_revision": 0
                }))
                .expect("encode"),
            ))
            .expect("req");
        router1.oneshot(req).await.expect("sub1 dispatch")
    });
    let staged1 =
        collect_domain_events_from_body(&mut sse_body1, &mut sse_buf1, 2, SSE_TIMEOUT).await;
    assert_eq!(staged1[0].id, Some(1));
    assert_eq!(staged1[1].id, Some(2));
    gate.notify_one();
    let sub1_resp = sub1_task.await.expect("sub1 joins");
    assert_eq!(sub1_resp.status(), StatusCode::OK);
    let rest1 =
        collect_domain_events_from_body(&mut sse_body1, &mut sse_buf1, 10, SSE_TIMEOUT).await;
    assert_eq!(rest1.last().and_then(|f| f.id), Some(12));

    let mut client_before_crash = ConvergenceClientState::new(NIGHT_WIRE_ROOM_ID);
    let (snap1_status, snap1) = process1
        .request_json(
            Method::GET,
            &format!("/api/v1/rooms/{NIGHT_WIRE_ROOM_ID}/snapshot"),
            None,
            None,
        )
        .await;
    assert_eq!(snap1_status, StatusCode::OK);
    assert!(client_before_crash.apply_snapshot(snap1));
    assert_eq!(client_before_crash.applied_watermark, 12);

    // Start Submission 2 (gated) and wait until staged progress (events 13, 14)
    // is durably committed and observed over SSE.
    let router2 = process1.router.clone();
    let cookie2 = process1.cookie.clone();
    let in_flight_sub2 = tokio::spawn(async move {
        let req = Request::builder()
            .method(Method::POST)
            .uri(format!("/api/v1/rooms/{NIGHT_WIRE_ROOM_ID}/submissions"))
            .header(HOST, SYNTHETIC_HOST)
            .header(ORIGIN, SYNTHETIC_ORIGIN)
            .header(COOKIE, cookie2)
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(
                serde_json::to_vec(&json!({
                    "prompt": NIGHT_WIRE_STARTER_PROMPT,
                    "idempotency_key": "qual-restart:0002",
                    "expected_revision": 5
                }))
                .expect("encode"),
            ))
            .expect("req");
        router2.oneshot(req).await.expect("sub2 dispatch")
    });
    let staged2 =
        collect_domain_events_from_body(&mut sse_body1, &mut sse_buf1, 2, SSE_TIMEOUT).await;
    assert_eq!(
        staged2
            .iter()
            .map(|f| (f.id, f.data["payload"]["status"].as_str()))
            .collect::<Vec<_>>(),
        vec![(Some(13), Some("pending")), (Some(14), Some("active"))]
    );
    assert!(!in_flight_sub2.is_finished());

    // Simulate abrupt process interruption: abort in-flight request, drop SSE stream
    // and server services (releasing exclusive store ownership and stopping dispatcher).
    in_flight_sub2.abort();
    let _ = in_flight_sub2.await;
    drop(sse_body1);
    drop(process1);

    // --- Process #2: restart over the exact same on-disk SQLite store ---
    let restart_secret = "2222222222222222222222222222222222222222222222222222222222222222";
    let process2 = RestartableInstance::boot(
        &home,
        restart_secret,
        ProgressSchedule::ObservationWindow(Duration::ZERO),
    )
    .await;

    // Pre-restart session cookie must be rejected after restart.
    let (stale_cookie_status, stale_cookie_body) = process2
        .request_json(Method::GET, "/api/v1/session", None, Some(&old_cookie))
        .await;
    assert_eq!(stale_cookie_status, StatusCode::UNAUTHORIZED);
    assert_eq!(stale_cookie_body["code"], "unauthorized");

    // Path A: Reconnect SSE from pre-restart cursor Last-Event-ID = 12.
    // Startup reconciliation finalized submission 2 (15..=24), so replay delivers
    // strictly 13..=24 in order with zero gaps or duplicates.
    let mut sse_body2 = process2
        .open_sse_body(
            NIGHT_WIRE_ROOM_ID,
            Some(&client_before_crash.cursor_header()),
        )
        .await;
    let mut sse_buf2 = String::new();
    let replayed_after_restart =
        collect_domain_events_from_body(&mut sse_body2, &mut sse_buf2, 12, SSE_TIMEOUT).await;
    assert_eq!(
        replayed_after_restart
            .iter()
            .map(|f| f.id)
            .collect::<Vec<_>>(),
        (13_i64..=24).map(Some).collect::<Vec<_>>()
    );
    for frame in replayed_after_restart {
        assert!(matches!(
            client_before_crash.apply_frame(frame),
            FrameApplyOutcome::Applied(_)
        ));
    }
    assert_eq!(client_before_crash.applied_watermark, 24);

    // Path B: Client retries the interrupted submission with the original
    // idempotency key and expected_revision=5 -> idempotent replay without duplicates.
    let (retry_status, retry_body) = process2
        .request_json(
            Method::POST,
            &format!("/api/v1/rooms/{NIGHT_WIRE_ROOM_ID}/submissions"),
            Some(json!({
                "prompt": NIGHT_WIRE_STARTER_PROMPT,
                "idempotency_key": "qual-restart:0002",
                "expected_revision": 5
            })),
            None,
        )
        .await;
    assert_eq!(retry_status, StatusCode::OK);
    assert_eq!(retry_body["status"], "filed");
    assert_eq!(retry_body["revision"], 10);

    // Durable event count must remain exactly 24 (zero duplicate commits).
    let room_id = RoomId::parse(NIGHT_WIRE_ROOM_ID).expect("room id");
    let committed_24 = process2
        .services
        .mutations()
        .committed_events(&room_id, 0)
        .await
        .expect("read committed events after restart");
    assert_eq!(committed_24.len(), 24);

    // Path C: Polling fallback snapshot converges identically with replayed SSE state.
    let (polled_status, polled_snap24) = process2
        .request_json(
            Method::GET,
            &format!("/api/v1/rooms/{NIGHT_WIRE_ROOM_ID}/snapshot"),
            None,
            None,
        )
        .await;
    assert_eq!(polled_status, StatusCode::OK);
    assert_eq!(polled_snap24["watermark"]["event_seq"], 24);
    assert_eq!(polled_snap24["revision"], 10);
    assert_eq!(polled_snap24["counts"]["dispatches"], 2);

    let mut polling_after_restart = ConvergenceClientState::new(NIGHT_WIRE_ROOM_ID);
    assert!(polling_after_restart.apply_snapshot(polled_snap24.clone()));
    assert!(client_before_crash.apply_snapshot(polled_snap24));
    assert_eq!(
        client_before_crash.canonical_view_sha256(),
        polling_after_restart.canonical_view_sha256()
    );

    // Commit Submission 3 after restart (25..=36) and verify live SSE + polling converge.
    let (sub3_status, sub3_body) = process2
        .request_json(
            Method::POST,
            &format!("/api/v1/rooms/{NIGHT_WIRE_ROOM_ID}/submissions"),
            Some(json!({
                "prompt": NIGHT_WIRE_STARTER_PROMPT,
                "idempotency_key": "qual-restart:0003",
                "expected_revision": 10
            })),
            None,
        )
        .await;
    assert_eq!(sub3_status, StatusCode::OK);
    assert_eq!(sub3_body["revision"], 15);

    let tail_after_restart =
        collect_domain_events_from_body(&mut sse_body2, &mut sse_buf2, 12, SSE_TIMEOUT).await;
    assert_eq!(
        tail_after_restart.iter().map(|f| f.id).collect::<Vec<_>>(),
        (25_i64..=36).map(Some).collect::<Vec<_>>()
    );
    for frame in tail_after_restart {
        assert!(matches!(
            client_before_crash.apply_frame(frame),
            FrameApplyOutcome::Applied(_)
        ));
    }
    let (final_status, final_snap36) = process2
        .request_json(
            Method::GET,
            &format!("/api/v1/rooms/{NIGHT_WIRE_ROOM_ID}/snapshot"),
            None,
            None,
        )
        .await;
    assert_eq!(final_status, StatusCode::OK);
    assert!(client_before_crash.apply_snapshot(final_snap36.clone()));
    assert!(polling_after_restart.apply_snapshot(final_snap36));
    assert_eq!(
        client_before_crash.canonical_view_sha256(),
        polling_after_restart.canonical_view_sha256()
    );
    assert_eq!(client_before_crash.applied_watermark, 36);

    drop(sse_body2);
    drop(process2);
    drop(home);
}

/// 5. Membership change during live delivery and reconnection evaluates current
///    authorization: active stream receives `reset(authorization_changed)` and
///    closes, stale pre-revocation cursors are rejected with `403 Forbidden`,
///    polling fallback fails closed (`404 Not Found`) without restoring withdrawn
///    visibility, and re-granting membership allows clean snapshot + SSE convergence.
#[tokio::test]
async fn membership_revocation_during_reconnection_enforces_current_authorization_and_blocks_stale_cursors()
 {
    let fixture = QualificationFixture::night_wire_default().expect("default fixture");
    let harness = SyntheticQualificationHarness::boot(&fixture, HarnessConfig::default())
        .await
        .expect("boot membership-revocation harness");
    let owner = harness
        .authenticated_client(OWNER_PRINCIPAL)
        .await
        .expect("bootstrap owner");
    let collaborator = harness
        .authenticated_client(COLLABORATOR_PRINCIPAL)
        .await
        .expect("bootstrap collaborator");

    // Owner commits submission 1 (events 1..=12, revision 5) while collaborator is a member.
    submit_ok(&owner, "qual-auth-0001", Some(0)).await;

    let mut collab_state = ConvergenceClientState::new(NIGHT_WIRE_ROOM_ID);
    let initial_collab_snap = fetch_snapshot_ok(&collaborator, NIGHT_WIRE_ROOM_ID).await;
    assert_eq!(initial_collab_snap["watermark"]["event_seq"], 12);
    assert!(collab_state.apply_snapshot(initial_collab_snap));

    let mut collab_sse = collaborator
        .open_sse_stream(NIGHT_WIRE_ROOM_ID, Some("0"))
        .await
        .expect("collaborator opens authorized SSE stream");
    let initial_frames = collab_sse
        .collect_domain_events(12, SSE_TIMEOUT)
        .await
        .expect("collaborator receives authorized events 1..=12");
    assert_eq!(initial_frames.last().and_then(|f| f.id), Some(12));

    // Owner also keeps an active stream to prove revocation is strictly principal-scoped.
    let mut owner_sse = owner
        .open_sse_stream(NIGHT_WIRE_ROOM_ID, Some("12"))
        .await
        .expect("owner opens SSE stream at head");

    // Revoke collaborator's room membership and signal active SSE streams.
    let removed = sqlx::query("DELETE FROM room_members WHERE room_id = ? AND principal_id = ?")
        .bind(NIGHT_WIRE_ROOM_ID)
        .bind(COLLABORATOR_PRINCIPAL.principal_id)
        .execute(harness.pool())
        .await
        .expect("revoke collaborator membership");
    assert_eq!(removed.rows_affected(), 1);

    let room_id = RoomId::parse(NIGHT_WIRE_ROOM_ID).expect("room id");
    let collab_id = COLLABORATOR_PRINCIPAL
        .principal_id()
        .expect("collaborator principal id");
    let reset_count = harness
        .services()
        .sse()
        .authorization_changed(&room_id, &collab_id);
    assert_eq!(
        reset_count, 1,
        "exactly collaborator's active stream must be reset on revocation"
    );

    // Collaborator's active stream immediately receives reset(authorization_changed) and closes.
    let auth_reset = next_non_heartbeat_frame(&mut collab_sse, SSE_TIMEOUT)
        .await
        .expect("receive authorization_changed reset");
    assert_eq!(
        collab_state.apply_frame(auth_reset),
        FrameApplyOutcome::ResetRequired {
            reason: "authorization_changed".to_owned(),
            snapshot_url: format!("/api/v1/rooms/{NIGHT_WIRE_ROOM_ID}/snapshot"),
        }
    );
    assert_stream_closed(&mut collab_sse, SSE_TIMEOUT).await;
    drop(collab_sse);

    // Owner commits submission 2 (13..=24) after collaborator's membership was withdrawn.
    submit_ok(&owner, "qual-auth-0002", Some(5)).await;
    let owner_frames = owner_sse
        .collect_domain_events(12, SSE_TIMEOUT)
        .await
        .expect("owner stream remains healthy and receives 13..=24");
    assert_eq!(
        owner_frames.iter().map(|f| f.id).collect::<Vec<_>>(),
        (13_i64..=24).map(Some).collect::<Vec<_>>()
    );

    // Revoked collaborator attempts SSE reconnection with stale pre-revocation cursors
    // (mid-stream "5", pre-revocation head "12", "0", and absent cursor). Every attempt
    // must evaluate current authorization and fail closed with 403 Forbidden.
    for stale_cursor in [Some("5"), Some("12"), Some("0"), None] {
        let resp = collaborator
            .open_sse_response(NIGHT_WIRE_ROOM_ID, stale_cursor, true)
            .await
            .expect("revoked SSE reconnect response");
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "stale cursor {stale_cursor:?} must not bypass revoked membership"
        );
        let bytes = to_bytes(resp.into_body(), MAX_BODY_BYTES)
            .await
            .expect("read 403 body");
        let body: Value = serde_json::from_slice(&bytes).expect("problem JSON");
        assert_eq!(body["code"], "forbidden");
    }

    // Revoked collaborator's snapshot / polling fallback also fails closed (404 Not Found),
    // preventing restoration of withdrawn visibility. Client discards cached room state.
    let revoked_snapshot = collaborator
        .get_room_snapshot(NIGHT_WIRE_ROOM_ID)
        .await
        .expect("revoked snapshot response");
    assert_eq!(revoked_snapshot.status, StatusCode::NOT_FOUND);
    assert_eq!(revoked_snapshot.body["code"], "room_not_found");
    collab_state.discard_on_authorization_loss();
    assert!(collab_state.snapshot.is_none());
    assert_eq!(collab_state.applied_watermark, 0);

    // Re-grant membership: collaborator can once again fetch authoritative snapshot
    // at watermark 24, resume SSE from 24, and converge cleanly on submission 3 (25..=36).
    sqlx::query("INSERT INTO room_members (room_id, principal_id, role) VALUES (?, ?, 'member')")
        .bind(NIGHT_WIRE_ROOM_ID)
        .bind(COLLABORATOR_PRINCIPAL.principal_id)
        .execute(harness.pool())
        .await
        .expect("re-grant collaborator membership");

    let reauthorized_snap = fetch_snapshot_ok(&collaborator, NIGHT_WIRE_ROOM_ID).await;
    assert_eq!(reauthorized_snap["watermark"]["event_seq"], 24);
    assert!(collab_state.apply_snapshot(reauthorized_snap));

    let mut collab_resumed = collaborator
        .open_sse_stream(NIGHT_WIRE_ROOM_ID, Some(&collab_state.cursor_header()))
        .await
        .expect("re-authorized collaborator opens SSE at watermark 24");
    submit_ok(&owner, "qual-auth-0003", Some(10)).await;

    let collab_tail = collab_resumed
        .collect_domain_events(12, SSE_TIMEOUT)
        .await
        .expect("re-authorized collaborator receives 25..=36");
    assert_eq!(
        collab_tail.iter().map(|f| f.id).collect::<Vec<_>>(),
        (25_i64..=36).map(Some).collect::<Vec<_>>()
    );
    for frame in collab_tail {
        assert!(matches!(
            collab_state.apply_frame(frame),
            FrameApplyOutcome::Applied(_)
        ));
    }

    let owner_final = fetch_snapshot_ok(&owner, NIGHT_WIRE_ROOM_ID).await;
    let collab_final = fetch_snapshot_ok(&collaborator, NIGHT_WIRE_ROOM_ID).await;
    assert!(collab_state.apply_snapshot(collab_final));
    assert_eq!(
        collab_state.canonical_view_sha256(),
        canonical_snapshot_view_sha256(&owner_final)
    );
    assert_eq!(collab_state.applied_watermark, 36);

    drop(owner_sse);
    drop(collab_resumed);
    drop(owner);
    drop(collaborator);
    harness.shutdown().await.expect("shutdown auth harness");
}
