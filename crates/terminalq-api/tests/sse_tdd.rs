use axum::Router;
use axum::body::Body;
use axum::http::header::{CONTENT_TYPE, COOKIE, HOST, ORIGIN, SET_COOKIE};
use axum::http::{Method, Request, StatusCode};
use chrono::{DateTime, Utc};
use http_body_util::BodyExt;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use terminalq_api::auth::AuthState;
use terminalq_api::config::{AppConfig, Mode};
use terminalq_api::health::LiveDependencies;
use terminalq_api::server::{
    ServerError, bind, initialize_services, router_with_auth_and_services,
    router_with_auth_and_sse, serve_on_with_auth_and_services,
};
use terminalq_api::sse::{PublishDisposition, SseLimits, SseService, SubscribeError, UtcClock};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::{EventId, IdempotencyKey};
use terminalq_domain::room::{ResourceId, RoomId};
use terminalq_runtime::submission::{NIGHT_WIRE_STARTER_PROMPT, ProgressSchedule};
use terminalq_store::dispatch::{DispatchFaultInjector, EventDispatcher};
use terminalq_store::events::{EventStore, EventStoreError, ReplayReset};
use terminalq_store::idempotency::RequestFingerprint;
use terminalq_store::tx::{
    AtomicMutationStore, CommittedEventPublisher, CreateResourceMutation, NewEvent,
    UpdateResourceMutation,
};
use tower::ServiceExt;

const INITIAL_MIGRATION: &str = include_str!("../../terminalq-store/migrations/0001_initial.sql");
const DISPATCH_MIGRATION: &str =
    include_str!("../../terminalq-store/migrations/0003_event_dispatch_cursors.sql");

#[derive(Debug)]
struct FixedClock;

impl UtcClock for FixedClock {
    fn now(&self) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-01-01T00:15:00Z")
            .expect("fixed UTC timestamp")
            .with_timezone(&Utc)
    }
}

struct TestContext {
    pool: sqlx::SqlitePool,
    mutations: AtomicMutationStore,
    service: SseService,
}

async fn context() -> TestContext {
    let options = SqliteConnectOptions::from_str("sqlite::memory:")
        .expect("sqlite options")
        .foreign_keys(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .expect("connect sqlite memory");
    sqlx::raw_sql(INITIAL_MIGRATION)
        .execute(&pool)
        .await
        .expect("apply initial migration");
    sqlx::raw_sql(DISPATCH_MIGRATION)
        .execute(&pool)
        .await
        .expect("apply dispatch migration");
    for (id, name) in [
        ("prn_owner_human", "Local Owner"),
        ("prn_other_human", "Other Owner"),
    ] {
        sqlx::query(
            "INSERT INTO principals (id, kind, display_name, created_at) VALUES (?, 'human', ?, '2026-01-01T00:00:00Z')",
        )
        .bind(id)
        .bind(name)
        .execute(&pool)
        .await
        .expect("seed principal");
    }
    sqlx::query(
        "INSERT INTO rooms (id, owner_principal_id, title, created_at) VALUES ('room_night_wire', 'prn_owner_human', 'Night Wire', '2026-01-01T00:00:00Z')",
    )
    .execute(&pool)
    .await
    .expect("seed Night Wire room");
    sqlx::query(
        "INSERT INTO rooms (id, owner_principal_id, title, created_at) VALUES ('room_other', 'prn_other_human', 'Other Room', '2026-01-01T00:00:00Z')",
    )
    .execute(&pool)
    .await
    .expect("seed other room");

    terminalq_store::migrations::migrate(&pool)
        .await
        .expect("migrate test store");
    let mutations = AtomicMutationStore::new(pool.clone());
    mutations.initialize().await.expect("initialize store");
    let service = SseService::with_timing(
        EventStore::new(pool.clone()),
        Duration::from_millis(50),
        Arc::new(FixedClock),
    );
    TestContext {
        pool,
        mutations,
        service,
    }
}

async fn authenticated_public_sse(label: &str) -> (Router, SseService, String) {
    let context = context().await;
    commit_events(
        &context,
        "room_night_wire",
        &format!("submission_{label}"),
        1,
        1,
    )
    .await;
    let app_home = std::env::temp_dir().join(format!(
        "terminalq-sse-handoff-{label}-{}",
        std::process::id()
    ));
    let secret = "c".repeat(64);
    let auth = AuthState::from_bootstrap_secret(&secret, Mode::Synthetic);
    let service = SseService::with_timing(
        EventStore::new(context.pool.clone()),
        Duration::from_millis(50),
        Arc::new(FixedClock),
    );
    let app = router_with_auth_and_sse(
        AppConfig::new(app_home, Mode::Synthetic),
        LiveDependencies::default(),
        auth,
        service.clone(),
    );
    let bootstrap = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/session/bootstrap")
                .header(HOST, "127.0.0.1:7313")
                .header(ORIGIN, "http://127.0.0.1:7313")
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(format!(r#"{{"secret":"{secret}"}}"#)))
                .expect("bootstrap request"),
        )
        .await
        .expect("bootstrap response");
    assert_eq!(bootstrap.status(), StatusCode::OK);
    let cookie = bootstrap
        .headers()
        .get(SET_COOKIE)
        .expect("session cookie")
        .to_str()
        .expect("ASCII cookie")
        .split(';')
        .next()
        .expect("cookie pair")
        .to_owned();
    (app, service, cookie)
}

fn public_sse_request(cookie: &str) -> Request<Body> {
    Request::builder()
        .uri("/api/v1/rooms/room_night_wire/events")
        .header(HOST, "127.0.0.1:7313")
        .header(COOKIE, cookie)
        .header("last-event-id", "0")
        .body(Body::empty())
        .expect("public SSE request")
}

async fn next_public_event_frame(response: &mut axum::response::Response) -> String {
    loop {
        let frame = tokio::time::timeout(Duration::from_millis(500), response.body_mut().frame())
            .await
            .expect("public SSE event arrives promptly")
            .expect("public SSE body remains open")
            .expect("public SSE body frame")
            .into_data()
            .expect("public SSE data frame");
        let frame = String::from_utf8(frame.to_vec()).expect("UTF-8 public SSE frame");
        if !frame.contains("event: heartbeat") {
            return frame;
        }
    }
}

fn production_config(label: &str) -> AppConfig {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let home = std::env::temp_dir().join(format!(
        "terminalq-sse-{label}-{}-{nonce}",
        std::process::id()
    ));
    let config = AppConfig::new(home, Mode::Synthetic);
    std::fs::create_dir_all(config.active_root()).expect("create active state root");
    config
}

fn principal(value: &str) -> PrincipalId {
    PrincipalId::parse(value).expect("valid principal id")
}

fn room(value: &str) -> RoomId {
    RoomId::parse(value).expect("valid room id")
}

async fn commit_events_with(
    pool: &sqlx::SqlitePool,
    mutations: &AtomicMutationStore,
    room_id: &str,
    resource_id: &str,
    first_event_number: usize,
    count: usize,
) {
    let actor_principal_id = if room_id == "room_other" {
        "prn_other_human"
    } else {
        "prn_owner_human"
    };
    let room_id = room(room_id);
    let expected_revision = mutations
        .room_revision(&room_id)
        .await
        .expect("room revision");
    let events = (first_event_number..first_event_number + count)
        .map(|number| {
            NewEvent::new(
                EventId::parse(format!("evt_{resource_id}.{number:04}")).expect("valid event id"),
                "submission.filing",
                serde_json::json!({
                    "submission_id": resource_id,
                    "step_id": format!("step_{number:04}"),
                    "label": format!("Step {number}"),
                    "status": if number + 1 == first_event_number + count {
                        "complete"
                    } else {
                        "active"
                    },
                })
                .to_string(),
                format!("2026-01-01T00:00:{:02}Z", number % 60),
            )
            .expect("valid durable event")
        })
        .collect();
    mutations
        .create_resource(CreateResourceMutation {
            actor_principal_id: principal(actor_principal_id),
            operation: "room_submission_create".to_owned(),
            idempotency_key: IdempotencyKey::parse(format!("request:{resource_id}"))
                .expect("valid idempotency key"),
            request_fingerprint: RequestFingerprint::from_bytes(resource_id.as_bytes()),
            room_id,
            resource_id: ResourceId::parse(resource_id).expect("valid resource id"),
            expected_room_revision: Some(expected_revision),
            unmatchable_expected_room_revision: None,
            final_room_revision_json_pointer: None,
            state_json: r#"{"status":"filed"}"#.to_owned(),
            occurred_at: "2026-01-01T00:00:00Z".to_owned(),
            events,
        })
        .await
        .expect("commit resource and events");

    let _: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM durable_events")
        .fetch_one(pool)
        .await
        .expect("committed event rows are readable");
}

async fn commit_events(
    context: &TestContext,
    room_id: &str,
    resource_id: &str,
    first_event_number: usize,
    count: usize,
) {
    commit_events_with(
        &context.pool,
        &context.mutations,
        room_id,
        resource_id,
        first_event_number,
        count,
    )
    .await;
}

#[tokio::test]
async fn replay_is_ordered_and_frames_sequences_timestamps_and_heartbeats() {
    let context = context().await;
    commit_events(&context, "room_night_wire", "submission_ordered", 1, 2).await;

    let mut stream = context
        .service
        .subscribe(
            &principal("prn_owner_human"),
            &room("room_night_wire"),
            None,
        )
        .await
        .expect("authorized subscription");

    let first = stream.next_frame().await.expect("first event frame");
    let second = stream.next_frame().await.expect("second event frame");
    assert_eq!(first.id(), Some(1));
    assert_eq!(second.id(), Some(2));
    assert_eq!(first.event(), "submission.filing");
    assert_eq!(second.event(), "submission.filing");
    assert_eq!(first.data()["room_id"], "room_night_wire");
    assert_eq!(first.data()["room_seq"], 1);
    assert_eq!(first.data()["occurred_at"], "2026-01-01T00:00:01Z");
    assert_eq!(
        first.encode(),
        format!(
            "id: 1\nevent: submission.filing\ndata: {}\n\n",
            serde_json::to_string(first.data()).expect("single-line event JSON")
        )
    );

    let heartbeat = tokio::time::timeout(Duration::from_millis(100), stream.next_frame())
        .await
        .expect("heartbeat arrives")
        .expect("heartbeat frame");
    assert_eq!(heartbeat.id(), None);
    assert_eq!(heartbeat.event(), "heartbeat");
    assert_eq!(heartbeat.data()["at"], "2026-01-01T00:15:00Z");
    assert_eq!(heartbeat.data()["room_id"], "room_night_wire");
    assert!(!heartbeat.encode().starts_with("id:"));
}

#[tokio::test]
async fn bounded_overflow_never_blocks_publishers_and_resets_the_slow_stream() {
    let context = context().await;
    let mut stream = context
        .service
        .subscribe(
            &principal("prn_owner_human"),
            &room("room_night_wire"),
            Some("0"),
        )
        .await
        .expect("authorized empty subscription");
    commit_events(&context, "room_night_wire", "submission_overflow", 1, 65).await;
    let events = EventStore::new(context.pool.clone())
        .committed_after(&room("room_night_wire"), 0)
        .await
        .expect("committed overflow events");

    let dispositions: Vec<_> = events
        .into_iter()
        .map(|event| context.service.publish_committed(event))
        .collect();
    assert_eq!(
        dispositions
            .iter()
            .filter(|disposition| **disposition == PublishDisposition::QueueOverflow)
            .count(),
        1
    );

    let reset = stream.next_frame().await.expect("overflow reset frame");
    assert_eq!(reset.id(), None);
    assert_eq!(reset.event(), "reset");
    assert_eq!(reset.data()["required"], true);
    assert_eq!(reset.data()["reason"], "queue_overflow");
    assert_eq!(
        reset.data()["snapshot_url"],
        "/api/v1/rooms/room_night_wire/snapshot"
    );
    assert!(
        stream.next_frame().await.is_none(),
        "reset closes the stream"
    );
}

#[tokio::test]
async fn replay_watermark_filters_duplicate_live_publications_before_queue_capacity() {
    let context = context().await;
    commit_events(
        &context,
        "room_night_wire",
        "submission_handoff_duplicates",
        1,
        65,
    )
    .await;
    let committed = EventStore::new(context.pool.clone())
        .committed_after(&room("room_night_wire"), 0)
        .await
        .expect("committed handoff events");

    let mut stream = context
        .service
        .subscribe(
            &principal("prn_owner_human"),
            &room("room_night_wire"),
            Some("0"),
        )
        .await
        .expect("authorized replay subscription");

    for event in committed {
        assert_ne!(
            context.service.publish_committed(event),
            PublishDisposition::QueueOverflow,
            "replay duplicates must not consume the bounded live queue"
        );
    }

    for expected in 1..=65 {
        let frame = stream.next_frame().await.expect("replayed event");
        assert_eq!(frame.id(), Some(expected));
        assert_ne!(frame.event(), "reset");
    }
}

#[tokio::test]
async fn replay_resumes_after_last_event_id_and_authorization_is_room_scoped() {
    let context = context().await;
    commit_events(&context, "room_night_wire", "submission_replay", 1, 3).await;
    commit_events(&context, "room_other", "submission_other", 1, 1).await;

    let denied = context
        .service
        .subscribe(
            &principal("prn_other_human"),
            &room("room_night_wire"),
            Some("0"),
        )
        .await;
    assert!(matches!(
        denied,
        Err(SubscribeError::Store(EventStoreError::Unauthorized))
    ));

    let mut resumed = context
        .service
        .subscribe(
            &principal("prn_owner_human"),
            &room("room_night_wire"),
            Some("1"),
        )
        .await
        .expect("authorized replay");
    let second = resumed.next_frame().await.expect("sequence two");
    let third = resumed.next_frame().await.expect("sequence three");
    assert_eq!((second.id(), third.id()), (Some(2), Some(3)));
    assert_eq!(second.data()["room_id"], "room_night_wire");
    assert_eq!(third.data()["room_id"], "room_night_wire");
    let heartbeat = resumed.next_frame().await.expect("heartbeat after replay");
    assert_eq!(heartbeat.event(), "heartbeat");

    let mut other = context
        .service
        .subscribe(&principal("prn_other_human"), &room("room_other"), None)
        .await
        .expect("other room subscription");
    let other_event = other.next_frame().await.expect("other room event");
    assert_eq!(other_event.id(), Some(1));
    assert_eq!(other_event.data()["room_id"], "room_other");
}

#[tokio::test]
async fn live_publication_is_ordered_and_never_crosses_room_boundaries() {
    let context = context().await;
    let mut night_wire = context
        .service
        .subscribe(
            &principal("prn_owner_human"),
            &room("room_night_wire"),
            Some("0"),
        )
        .await
        .expect("Night Wire subscription");
    let mut other = context
        .service
        .subscribe(
            &principal("prn_other_human"),
            &room("room_other"),
            Some("0"),
        )
        .await
        .expect("other room subscription");

    commit_events(&context, "room_other", "submission_live_other", 1, 1).await;
    commit_events(&context, "room_night_wire", "submission_live_night", 1, 2).await;
    let other_events = EventStore::new(context.pool.clone())
        .committed_after(&room("room_other"), 0)
        .await
        .expect("other committed events");
    let night_events = EventStore::new(context.pool.clone())
        .committed_after(&room("room_night_wire"), 0)
        .await
        .expect("Night Wire committed events");
    for event in other_events.into_iter().chain(night_events) {
        assert_eq!(
            context.service.publish_committed(event),
            PublishDisposition::Delivered
        );
    }

    let first = night_wire
        .next_frame()
        .await
        .expect("Night Wire sequence one");
    let second = night_wire
        .next_frame()
        .await
        .expect("Night Wire sequence two");
    assert_eq!((first.id(), second.id()), (Some(1), Some(2)));
    assert_eq!(first.data()["room_id"], "room_night_wire");
    assert_eq!(second.data()["room_id"], "room_night_wire");
    let isolated = other.next_frame().await.expect("other room sequence one");
    assert_eq!(isolated.id(), Some(1));
    assert_eq!(isolated.data()["room_id"], "room_other");
}

#[tokio::test]
async fn expired_replay_internal_gaps_and_ahead_cursors_require_snapshot_reset() {
    let expired = context().await;
    commit_events(&expired, "room_night_wire", "submission_expired", 1, 3).await;
    sqlx::query(
        "DELETE FROM durable_events WHERE room_id = 'room_night_wire' AND room_sequence = 1",
    )
    .execute(&expired.pool)
    .await
    .expect("expire oldest event");
    let mut expired_stream = expired
        .service
        .subscribe(
            &principal("prn_owner_human"),
            &room("room_night_wire"),
            None,
        )
        .await
        .expect("subscription returns reset");
    let expired_reset = expired_stream.next_frame().await.expect("expiry reset");
    assert_eq!(expired_reset.event(), "reset");
    assert_eq!(expired_reset.data()["reason"], "replay_expired");
    assert!(expired_stream.next_frame().await.is_none());

    let gap = context().await;
    commit_events(&gap, "room_night_wire", "submission_gap", 1, 3).await;
    sqlx::query(
        "DELETE FROM durable_events WHERE room_id = 'room_night_wire' AND room_sequence = 2",
    )
    .execute(&gap.pool)
    .await
    .expect("create internal replay gap");
    let mut gap_stream = gap
        .service
        .subscribe(
            &principal("prn_owner_human"),
            &room("room_night_wire"),
            Some("0"),
        )
        .await
        .expect("subscription returns reset");
    let gap_reset = gap_stream.next_frame().await.expect("gap reset");
    assert_eq!(gap_reset.event(), "reset");
    assert_eq!(gap_reset.data()["reason"], "sequence_gap");
    assert!(gap_stream.next_frame().await.is_none());

    let mut ahead = gap
        .service
        .subscribe(
            &principal("prn_owner_human"),
            &room("room_night_wire"),
            Some("99"),
        )
        .await
        .expect("ahead cursor returns reset");
    let ahead_reset = ahead.next_frame().await.expect("ahead reset");
    assert_eq!(ahead_reset.data()["reason"], "sequence_gap");
    assert!(ahead.next_frame().await.is_none());
    let mut huge = gap
        .service
        .subscribe(
            &principal("prn_owner_human"),
            &room("room_night_wire"),
            Some("9223372036854775808"),
        )
        .await
        .expect("all-digit cursor above i64 range returns reset");
    let huge_reset = huge.next_frame().await.expect("huge cursor reset");
    assert_eq!(huge_reset.data()["reason"], "sequence_gap");
    assert!(huge.next_frame().await.is_none());
}

#[tokio::test]
async fn reconnect_after_an_unobserved_overflow_receives_reset_before_replay() {
    let context = context().await;
    let slow = context
        .service
        .subscribe(
            &principal("prn_owner_human"),
            &room("room_night_wire"),
            Some("0"),
        )
        .await
        .expect("slow subscription");
    commit_events(&context, "room_night_wire", "submission_reconnect", 1, 65).await;
    let events = EventStore::new(context.pool.clone())
        .committed_after(&room("room_night_wire"), 0)
        .await
        .expect("committed events");
    assert!(events.into_iter().any(|event| {
        context.service.publish_committed(event) == PublishDisposition::QueueOverflow
    }));
    drop(slow);

    let mut reconnected = context
        .service
        .subscribe(
            &principal("prn_owner_human"),
            &room("room_night_wire"),
            Some("0"),
        )
        .await
        .expect("reconnect is authorized");
    let reset = reconnected
        .next_frame()
        .await
        .expect("pending overflow reset");
    assert_eq!(reset.event(), "reset");
    assert_eq!(reset.data()["reason"], "queue_overflow");
    assert!(reconnected.next_frame().await.is_none());
}

#[tokio::test]
async fn snapshot_watermark_acknowledges_pending_overflow_and_registers_live() {
    let context = context().await;
    let slow = context
        .service
        .subscribe(
            &principal("prn_owner_human"),
            &room("room_night_wire"),
            Some("0"),
        )
        .await
        .expect("slow subscription");
    commit_events(
        &context,
        "room_night_wire",
        "submission_pending_reset",
        1,
        65,
    )
    .await;
    let events = EventStore::new(context.pool.clone())
        .committed_after(&room("room_night_wire"), 0)
        .await
        .expect("committed overflow events");
    assert!(events.iter().cloned().any(|event| {
        context.service.publish_committed(event) == PublishDisposition::QueueOverflow
    }));
    drop(slow);

    let live = context
        .service
        .subscribe(
            &principal("prn_owner_human"),
            &room("room_night_wire"),
            Some("65"),
        )
        .await
        .expect("snapshot watermark acknowledges overflow recovery");
    assert_eq!(
        context.service.publish_committed(events[0].clone()),
        PublishDisposition::Delivered,
        "confirmed snapshot recovery registers a bounded live queue"
    );
    drop(live);
}

#[tokio::test]
async fn overflow_snapshot_watermark_clears_floor_and_replays_later_events() {
    let context = context().await;
    let slow = context
        .service
        .subscribe(
            &principal("prn_owner_human"),
            &room("room_night_wire"),
            Some("0"),
        )
        .await
        .expect("slow subscription");
    commit_events(
        &context,
        "room_night_wire",
        "submission_recovery_floor",
        1,
        65,
    )
    .await;
    let events = EventStore::new(context.pool.clone())
        .committed_after(&room("room_night_wire"), 0)
        .await
        .expect("committed overflow events");
    assert!(events.iter().cloned().any(|event| {
        context.service.publish_committed(event) == PublishDisposition::QueueOverflow
    }));
    drop(slow);

    // The snapshot was read at watermark 65. A later commit must not make that
    // confirmed recovery stale: reconnect should replay only the new event.
    commit_events(
        &context,
        "room_night_wire",
        "submission_after_recovery",
        66,
        1,
    )
    .await;
    let mut recovered = context
        .service
        .subscribe(
            &principal("prn_owner_human"),
            &room("room_night_wire"),
            Some("65"),
        )
        .await
        .expect("snapshot watermark covers the overflow floor");
    let event = recovered
        .next_frame()
        .await
        .expect("event committed after snapshot");
    assert_eq!(event.id(), Some(66));
    assert_eq!(event.event(), "submission.filing");
}

#[tokio::test]
async fn corrupt_retained_event_reconnect_emits_sequence_gap_reset() {
    let context = context().await;
    commit_events(
        &context,
        "room_night_wire",
        "submission_corrupt_replay",
        1,
        1,
    )
    .await;
    sqlx::query("PRAGMA ignore_check_constraints = ON")
        .execute(&context.pool)
        .await
        .expect("enable corruption fixture");
    sqlx::query("UPDATE durable_events SET event_id = 'invalid' WHERE room_sequence = 1")
        .execute(&context.pool)
        .await
        .expect("corrupt retained event identity");

    let mut stream = context
        .service
        .subscribe(
            &principal("prn_owner_human"),
            &room("room_night_wire"),
            Some("0"),
        )
        .await
        .expect("authorized reconnect");
    let reset = stream
        .next_frame()
        .await
        .expect("corrupt replay requires snapshot reset");
    assert_eq!(reset.event(), "reset");
    assert_eq!(reset.data()["reason"], "sequence_gap");
    assert!(stream.next_frame().await.is_none());
}

#[tokio::test]
async fn malformed_retained_event_images_require_sequence_gap_reset() {
    for corruption in ["payload_schema", "entity_binding", "canonical_timestamp"] {
        let context = context().await;
        let resource_id = format!("submission_corrupt_{corruption}");
        commit_events(&context, "room_night_wire", &resource_id, 1, 1).await;
        sqlx::query("PRAGMA ignore_check_constraints = ON")
            .execute(&context.pool)
            .await
            .expect("enable corruption fixture");
        match corruption {
            "payload_schema" => {
                sqlx::query(
                    "UPDATE durable_events SET payload_json = \
                     '{\"submission_id\":\"submission_corrupt_payload_schema\"}' \
                     WHERE room_sequence = 1",
                )
                .execute(&context.pool)
                .await
                .expect("corrupt retained payload schema");
            }
            "entity_binding" => {
                sqlx::query(
                    "UPDATE durable_events SET payload_json = \
                     '{\"submission_id\":\"submission_different\",\"step_id\":\"step_0001\",\"label\":\"Step 1\",\"status\":\"complete\"}' \
                     WHERE room_sequence = 1",
                )
                .execute(&context.pool)
                .await
                .expect("corrupt retained entity binding");
            }
            "canonical_timestamp" => {
                sqlx::query(
                    "UPDATE durable_events SET occurred_at = '2026-01-01t00:00:01Z' \
                     WHERE room_sequence = 1",
                )
                .execute(&context.pool)
                .await
                .expect("corrupt retained canonical timestamp");
            }
            _ => unreachable!(),
        }

        let mut stream = context
            .service
            .subscribe(
                &principal("prn_owner_human"),
                &room("room_night_wire"),
                Some("0"),
            )
            .await
            .expect("authorized reconnect");
        let reset = stream
            .next_frame()
            .await
            .expect("corrupt event image requires snapshot reset");
        assert_eq!(reset.event(), "reset", "corruption {corruption}");
        assert_eq!(
            reset.data()["reason"],
            "sequence_gap",
            "corruption {corruption}"
        );
        assert!(stream.next_frame().await.is_none());
    }
}

#[tokio::test]
async fn malformed_last_event_id_is_rejected_without_opening_a_stream() {
    let context = context().await;
    for cursor in ["", "-1", "+1", "1.0", " 1"] {
        let result = context
            .service
            .subscribe(
                &principal("prn_owner_human"),
                &room("room_night_wire"),
                Some(cursor),
            )
            .await;
        assert!(
            matches!(result, Err(SubscribeError::InvalidLastEventId)),
            "accepted malformed cursor {cursor:?}"
        );
    }
}

#[tokio::test]
async fn authorization_change_resets_the_connection_and_reconnect_fails_closed() {
    let context = context().await;
    sqlx::query(
        "INSERT INTO room_members (room_id, principal_id, role) VALUES ('room_night_wire', 'prn_other_human', 'member')",
    )
    .execute(&context.pool)
    .await
    .expect("grant temporary room membership");
    let mut stream = context
        .service
        .subscribe(
            &principal("prn_other_human"),
            &room("room_night_wire"),
            Some("0"),
        )
        .await
        .expect("member subscription");

    sqlx::query(
        "DELETE FROM room_members WHERE room_id = 'room_night_wire' AND principal_id = 'prn_other_human'",
    )
    .execute(&context.pool)
    .await
    .expect("revoke temporary room membership");
    assert_eq!(
        context
            .service
            .authorization_changed(&room("room_night_wire"), &principal("prn_other_human"),),
        1
    );
    let reset = stream
        .next_frame()
        .await
        .expect("authorization reset frame");
    assert_eq!(reset.event(), "reset");
    assert_eq!(reset.data()["reason"], "authorization_changed");
    assert!(stream.next_frame().await.is_none());

    let denied = context
        .service
        .subscribe(
            &principal("prn_other_human"),
            &room("room_night_wire"),
            Some("0"),
        )
        .await;
    assert!(matches!(
        denied,
        Err(SubscribeError::Store(EventStoreError::Unauthorized))
    ));
}

#[tokio::test]
async fn authorization_change_clears_stale_pending_overflow_recovery() {
    let context = context().await;
    sqlx::query(
        "INSERT INTO room_members (room_id, principal_id, role) \
         VALUES ('room_night_wire', 'prn_other_human', 'member')",
    )
    .execute(&context.pool)
    .await
    .expect("grant temporary room membership");
    let slow = context
        .service
        .subscribe(
            &principal("prn_other_human"),
            &room("room_night_wire"),
            Some("0"),
        )
        .await
        .expect("temporary member subscription");
    commit_events(
        &context,
        "room_night_wire",
        "submission_revoked_overflow",
        1,
        65,
    )
    .await;
    let events = EventStore::new(context.pool.clone())
        .committed_after(&room("room_night_wire"), 0)
        .await
        .expect("overflow events");
    assert!(events.into_iter().any(|event| {
        context.service.publish_committed(event) == PublishDisposition::QueueOverflow
    }));
    drop(slow);

    sqlx::query(
        "DELETE FROM room_members \
         WHERE room_id = 'room_night_wire' AND principal_id = 'prn_other_human'",
    )
    .execute(&context.pool)
    .await
    .expect("revoke membership");
    context
        .service
        .authorization_changed(&room("room_night_wire"), &principal("prn_other_human"));
    sqlx::query(
        "INSERT INTO room_members (room_id, principal_id, role) \
         VALUES ('room_night_wire', 'prn_other_human', 'member')",
    )
    .execute(&context.pool)
    .await
    .expect("regrant membership");

    let mut reconnected = context
        .service
        .subscribe(
            &principal("prn_other_human"),
            &room("room_night_wire"),
            Some("0"),
        )
        .await
        .expect("regranted member reconnects without stale recovery state");
    let frame = reconnected
        .next_frame()
        .await
        .expect("retained replay event");
    assert_eq!(frame.event(), "submission.filing");
    assert_eq!(frame.id(), Some(1));
}

#[tokio::test]
async fn generated_overflow_reset_survives_disconnect_after_frame_generation() {
    let context = context().await;
    let mut slow = context
        .service
        .subscribe(
            &principal("prn_owner_human"),
            &room("room_night_wire"),
            Some("0"),
        )
        .await
        .expect("slow subscription");
    commit_events(&context, "room_night_wire", "submission_unacked", 1, 65).await;
    let events = EventStore::new(context.pool.clone())
        .committed_after(&room("room_night_wire"), 0)
        .await
        .expect("committed events");
    for event in events {
        context.service.publish_committed(event);
    }

    let reset = slow.next_frame().await.expect("generated overflow reset");
    assert_eq!(reset.data()["reason"], "queue_overflow");
    drop(slow);

    let mut reconnected = context
        .service
        .subscribe(
            &principal("prn_owner_human"),
            &room("room_night_wire"),
            Some("0"),
        )
        .await
        .expect("reconnect is authorized");
    let reset = reconnected
        .next_frame()
        .await
        .expect("unacknowledged reset remains pending");
    assert_eq!(reset.data()["reason"], "queue_overflow");
}

#[tokio::test]
async fn completed_older_reset_stream_cannot_clear_newer_subscriber_overflow() {
    let context = context().await;
    let mut older = context
        .service
        .subscribe(
            &principal("prn_owner_human"),
            &room("room_night_wire"),
            Some("0"),
        )
        .await
        .expect("older slow subscription");
    let mut newer = context
        .service
        .subscribe(
            &principal("prn_owner_human"),
            &room("room_night_wire"),
            Some("0"),
        )
        .await
        .expect("newer subscription");

    commit_events(&context, "room_night_wire", "submission_aba_old", 1, 65).await;
    let first_batch = EventStore::new(context.pool.clone())
        .committed_after(&room("room_night_wire"), 0)
        .await
        .expect("first overflow batch");
    for event in first_batch {
        context.service.publish_committed(event);
        loop {
            let delivered = newer.next_frame().await.expect("newer subscriber drains");
            if delivered.event() == "heartbeat" {
                continue;
            }
            assert_eq!(delivered.event(), "submission.filing");
            break;
        }
    }
    let old_reset = older.next_frame().await.expect("older overflow reset");
    assert_eq!(old_reset.data()["reason"], "queue_overflow");

    commit_events(&context, "room_night_wire", "submission_aba_new", 66, 65).await;
    let second_batch = EventStore::new(context.pool.clone())
        .committed_after(&room("room_night_wire"), 65)
        .await
        .expect("second overflow batch");
    assert!(second_batch.into_iter().any(|event| {
        context.service.publish_committed(event) == PublishDisposition::QueueOverflow
    }));
    drop(newer);

    assert!(
        older.next_frame().await.is_none(),
        "older stream completion must not clear newer overflow recovery"
    );
    let mut reconnected = context
        .service
        .subscribe(
            &principal("prn_owner_human"),
            &room("room_night_wire"),
            Some("65"),
        )
        .await
        .expect("reconnect after newer overflow");
    let reset = reconnected
        .next_frame()
        .await
        .expect("newer overflow remains pending");
    assert_eq!(reset.data()["reason"], "queue_overflow");
}

#[tokio::test]
async fn independently_overflowed_subscribers_keep_distinct_unacked_resets() {
    let context = context().await;
    let mut first = context
        .service
        .subscribe(
            &principal("prn_owner_human"),
            &room("room_night_wire"),
            Some("0"),
        )
        .await
        .expect("first slow subscriber");
    let mut second = context
        .service
        .subscribe(
            &principal("prn_owner_human"),
            &room("room_night_wire"),
            Some("0"),
        )
        .await
        .expect("second slow subscriber");
    commit_events(
        &context,
        "room_night_wire",
        "submission_multi_overflow",
        1,
        65,
    )
    .await;
    let events = EventStore::new(context.pool.clone())
        .committed_after(&room("room_night_wire"), 0)
        .await
        .expect("overflow events");
    assert!(events.into_iter().any(|event| {
        context.service.publish_committed(event) == PublishDisposition::QueueOverflow
    }));

    let first_reset = first.next_frame().await.expect("first reset");
    assert_eq!(first_reset.data()["reason"], "queue_overflow");
    drop(first);
    let second_reset = second.next_frame().await.expect("second reset");
    assert_eq!(second_reset.data()["reason"], "queue_overflow");
    assert!(
        second.next_frame().await.is_none(),
        "second reset stream completes without clearing first recovery"
    );

    let mut reconnect = context
        .service
        .subscribe(
            &principal("prn_owner_human"),
            &room("room_night_wire"),
            Some("0"),
        )
        .await
        .expect("reconnect");
    let pending = reconnect
        .next_frame()
        .await
        .expect("first reset remains pending");
    assert_eq!(pending.event(), "reset");
    assert_eq!(pending.data()["reason"], "queue_overflow");
}

#[tokio::test]
async fn empty_replay_page_still_enforces_room_existence_and_authorization() {
    let context = context().await;
    let store = EventStore::new(context.pool.clone());
    let limits = terminalq_store::events::ReplayLimits {
        event_cap: 1,
        byte_cap: 1_000,
    };
    let denied = store
        .replay_page(
            &principal("prn_other_human"),
            &room("room_night_wire"),
            0,
            0,
            limits,
        )
        .await;
    assert!(matches!(denied, Err(EventStoreError::Unauthorized)));
    let missing = store
        .replay_page(
            &principal("prn_owner_human"),
            &room("room_missing"),
            0,
            0,
            limits,
        )
        .await;
    assert!(matches!(missing, Err(EventStoreError::RoomNotFound)));
}

#[tokio::test]
async fn terminal_reset_stream_never_registers_and_precedes_a_due_heartbeat() {
    let context = context().await;
    commit_events(
        &context,
        "room_night_wire",
        "submission_terminal_reset",
        1,
        1,
    )
    .await;
    let service = SseService::with_limits(
        EventStore::new(context.pool.clone()),
        Duration::from_millis(5),
        Arc::new(FixedClock),
        SseLimits {
            replay_event_cap: 8,
            replay_byte_cap: 1_000_000,
            subscriber_cap: 1,
        },
    );

    let mut resetting = service
        .subscribe(
            &principal("prn_owner_human"),
            &room("room_night_wire"),
            Some("999"),
        )
        .await
        .expect("ahead cursor returns a terminal reset stream");
    let event = EventStore::new(context.pool.clone())
        .committed_after(&room("room_night_wire"), 0)
        .await
        .expect("committed event")
        .pop()
        .expect("one event");
    assert_eq!(
        service.publish_committed(event),
        PublishDisposition::NoSubscribers,
        "a terminal reset stream must never consume a live queue slot"
    );
    let live = service
        .subscribe(
            &principal("prn_owner_human"),
            &room("room_night_wire"),
            Some("1"),
        )
        .await
        .expect("reset-only stream does not consume the subscriber cap");
    tokio::time::sleep(Duration::from_millis(10)).await;
    let reset = resetting.next_frame().await.expect("terminal reset frame");
    assert_eq!(reset.event(), "reset");
    assert_eq!(reset.data()["reason"], "sequence_gap");
    assert!(resetting.next_frame().await.is_none());
    drop(live);
}

#[tokio::test]
async fn retention_gap_resets_stream_and_dispatch_resumes_after_pruned_history() {
    let context = context().await;
    commit_events(&context, "room_night_wire", "submission_retained_gap", 1, 3).await;
    let mut stream = context
        .service
        .subscribe(
            &principal("prn_owner_human"),
            &room("room_night_wire"),
            Some("3"),
        )
        .await
        .expect("live stream at current durable cursor");
    sqlx::query(
        "DELETE FROM durable_events WHERE room_id = 'room_night_wire' AND room_sequence = 1",
    )
    .execute(&context.pool)
    .await
    .expect("prune oldest undispatched event");

    let dispatcher = EventDispatcher::start(
        context.pool.clone(),
        Arc::new(context.service.clone()),
        Duration::from_millis(5),
    );
    let mutations = AtomicMutationStore::with_dispatcher(context.pool.clone(), dispatcher.handle());
    let reset = tokio::time::timeout(Duration::from_millis(500), stream.next_frame())
        .await
        .expect("retention reset is dispatched")
        .expect("reset frame");
    assert_eq!(reset.event(), "reset");
    assert_eq!(reset.data()["reason"], "replay_expired");

    let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
    loop {
        let cursor: Option<i64> = sqlx::query_scalar(
            "SELECT last_dispatched_sequence FROM event_dispatch_cursors WHERE room_id = 'room_night_wire'",
        )
        .fetch_optional(&context.pool)
        .await
        .expect("read durable dispatch cursor");
        if cursor == Some(3) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "retention gap permanently stalled dispatch at {cursor:?}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let mut reconnected = context
        .service
        .subscribe(
            &principal("prn_owner_human"),
            &room("room_night_wire"),
            Some("3"),
        )
        .await
        .expect("reconnect after retention reset");
    commit_events_with(
        &context.pool,
        &mutations,
        "room_night_wire",
        "submission_after_retention_gap",
        4,
        1,
    )
    .await;
    let event = tokio::time::timeout(Duration::from_millis(500), reconnected.next_frame())
        .await
        .expect("dispatch resumes after retained gap")
        .expect("event frame");
    assert_eq!(event.id(), Some(4));
}

#[tokio::test]
async fn public_sse_observes_staged_submission_progress_and_interim_snapshot() {
    let config = production_config("submission-public-progress");
    std::fs::create_dir_all(&config.live_root).expect("create isolated live state root");
    let gate = Arc::new(tokio::sync::Notify::new());
    let services = initialize_services(&config)
        .await
        .expect("initialize production services")
        .start_dispatcher()
        .with_progress_schedule(ProgressSchedule::Gate(Arc::clone(&gate)));
    let secret = "d".repeat(64);
    let app = router_with_auth_and_services(
        config.clone(),
        LiveDependencies::default(),
        AuthState::from_bootstrap_secret(&secret, Mode::Synthetic),
        services,
    );
    let bootstrap = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/session/bootstrap")
                .header(HOST, "127.0.0.1:7313")
                .header(ORIGIN, "http://127.0.0.1:7313")
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(format!(r#"{{"secret":"{secret}"}}"#)))
                .expect("bootstrap request"),
        )
        .await
        .expect("bootstrap response");
    assert_eq!(bootstrap.status(), StatusCode::OK);
    let cookie = bootstrap
        .headers()
        .get(SET_COOKIE)
        .expect("session cookie")
        .to_str()
        .expect("ASCII cookie")
        .split(';')
        .next()
        .expect("cookie pair")
        .to_owned();

    let mut events = app
        .clone()
        .oneshot(public_sse_request(&cookie))
        .await
        .expect("public SSE response");
    assert_eq!(events.status(), StatusCode::OK);
    assert_eq!(
        events.headers().get(CONTENT_TYPE),
        Some(&axum::http::HeaderValue::from_static("text/event-stream"))
    );

    let submission_app = app.clone();
    let submission_cookie = cookie.clone();
    let submission = tokio::spawn(async move {
        submission_app
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/v1/rooms/room_night_wire/submissions")
                    .header(HOST, "127.0.0.1:7313")
                    .header(ORIGIN, "http://127.0.0.1:7313")
                    .header(COOKIE, submission_cookie)
                    .header(CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        serde_json::json!({
                            "prompt": NIGHT_WIRE_STARTER_PROMPT,
                            "idempotency_key": "public-sse:staged-progress",
                            "expected_revision": 0,
                        })
                        .to_string(),
                    ))
                    .expect("submission request"),
            )
            .await
            .expect("submission response")
    });

    let pending = next_public_event_frame(&mut events).await;
    assert!(
        pending.starts_with("id: 1\nevent: submission.filing\ndata: "),
        "{pending}"
    );
    assert!(pending.contains("\"status\":\"pending\""), "{pending}");

    let snapshot = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/rooms/room_night_wire/snapshot")
                .header(HOST, "127.0.0.1:7313")
                .header(ORIGIN, "http://127.0.0.1:7313")
                .header(COOKIE, &cookie)
                .body(Body::empty())
                .expect("interim snapshot request"),
        )
        .await
        .expect("interim snapshot response");
    assert_eq!(snapshot.status(), StatusCode::OK);
    let snapshot: serde_json::Value = serde_json::from_slice(
        &snapshot
            .into_body()
            .collect()
            .await
            .expect("interim snapshot body")
            .to_bytes(),
    )
    .expect("interim snapshot JSON");
    assert_eq!(snapshot["revision"], 1);
    assert_eq!(snapshot["filing"]["steps"][0]["status"], "active");
    assert_eq!(snapshot["filing"]["steps"][1]["status"], "pending");
    assert_eq!(snapshot["artifacts"].as_array().map(Vec::len), Some(0));

    let active = next_public_event_frame(&mut events).await;
    assert!(
        active.starts_with("id: 2\nevent: submission.filing\ndata: "),
        "{active}"
    );
    assert!(active.contains("\"status\":\"active\""), "{active}");
    assert!(
        !submission.is_finished(),
        "deterministic progress gate must hold finalization until the interim observation completes"
    );

    gate.notify_one();
    let submission = submission.await.expect("submission task");
    assert_eq!(submission.status(), StatusCode::OK);

    let completed = next_public_event_frame(&mut events).await;
    assert!(
        completed.starts_with("id: 3\nevent: submission.filing\ndata: "),
        "{completed}"
    );
    assert!(completed.contains("\"status\":\"complete\""), "{completed}");

    drop(events);
    drop(app);
    let _ = std::fs::remove_dir_all(&config.home);
}

#[tokio::test]
async fn second_service_for_same_store_cannot_steal_first_server_dispatch() {
    let config = production_config("exclusive-owner");
    let prepared = initialize_services(&config)
        .await
        .expect("first service owns store");
    let second = initialize_services(&config).await;
    assert!(
        matches!(
            second,
            Err(ServerError::Store { ref message }) if message.contains("already in use")
        ),
        "second service must fail while the first owns the store: {second:?}"
    );

    let (listener, _) = bind(0).await.expect("bind first server");
    let services = prepared.start_dispatcher();
    let sse = services.sse().clone();
    let mutations = services.mutations().clone();
    let mut stream = sse
        .subscribe(
            &principal("prn_owner_human"),
            &room("room_night_wire"),
            Some("0"),
        )
        .await
        .expect("first server stream");
    let server = tokio::spawn(serve_on_with_auth_and_services(
        listener,
        config.clone(),
        LiveDependencies::default(),
        AuthState::from_bootstrap_secret(&"a".repeat(64), Mode::Synthetic),
        services,
    ));

    let pool = terminalq_store::startup::open_local(&config.store_path(), true)
        .await
        .expect("open owned store through SQLite");
    commit_events_with(
        &pool,
        &mutations,
        "room_night_wire",
        "submission_exclusive_owner",
        1,
        1,
    )
    .await;
    let event = tokio::time::timeout(Duration::from_millis(500), stream.next_frame())
        .await
        .expect("first server receives committed event")
        .expect("event frame");
    assert_eq!(event.id(), Some(1));
    assert_eq!(event.event(), "submission.filing");

    server.abort();
    let _ = server.await;
    pool.close().await;
    drop(stream);
    drop(mutations);
    drop(sse);
    let _ = std::fs::remove_dir_all(&config.home);
}

#[tokio::test]
async fn failed_bind_never_starts_dispatch_or_consumes_the_durable_cursor() {
    let config = production_config("failed-bind");
    let prepared = initialize_services(&config)
        .await
        .expect("prepare services without dispatch");
    let pool = terminalq_store::startup::open_local(&config.store_path(), true)
        .await
        .expect("open prepared store through SQLite");
    commit_events_with(
        &pool,
        prepared.mutations(),
        "room_night_wire",
        "submission_before_failed_bind",
        1,
        1,
    )
    .await;

    let occupied = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .expect("reserve failed-bind port");
    let occupied_port = occupied.local_addr().expect("occupied address").port();
    let failed = bind(occupied_port).await;
    assert!(matches!(failed, Err(ServerError::Bind { .. })));
    tokio::time::sleep(Duration::from_millis(300)).await;
    let cursor: Option<i64> = sqlx::query_scalar(
        "SELECT last_dispatched_sequence FROM event_dispatch_cursors WHERE room_id = 'room_night_wire'",
    )
    .fetch_optional(&pool)
    .await
    .expect("read durable dispatch cursor");
    assert_eq!(cursor, None, "failed bind must not start dispatcher");

    drop(occupied);
    let (listener, _) = bind(0).await.expect("bind first server after retry");
    let mut stream = prepared
        .sse()
        .subscribe(
            &principal("prn_owner_human"),
            &room("room_night_wire"),
            Some("1"),
        )
        .await
        .expect("first server stream");
    let services = prepared.start_dispatcher();
    let mutations = services.mutations().clone();
    let server = tokio::spawn(serve_on_with_auth_and_services(
        listener,
        config.clone(),
        LiveDependencies::default(),
        AuthState::from_bootstrap_secret(&"a".repeat(64), Mode::Synthetic),
        services,
    ));
    commit_events_with(
        &pool,
        &mutations,
        "room_night_wire",
        "submission_after_successful_bind",
        2,
        1,
    )
    .await;
    let event = tokio::time::timeout(Duration::from_millis(500), stream.next_frame())
        .await
        .expect("first server stream receives event after successful bind")
        .expect("event frame");
    assert_eq!(event.id(), Some(2));
    assert_eq!(event.event(), "submission.filing");

    server.abort();
    let _ = server.await;
    pool.close().await;
    drop(stream);
    drop(mutations);
    let _ = std::fs::remove_dir_all(&config.home);
}

#[tokio::test]
async fn committed_mutation_publishes_without_a_manual_hub_call() {
    let context = context().await;
    let dispatcher = EventDispatcher::start(
        context.pool.clone(),
        Arc::new(context.service.clone()),
        Duration::from_millis(5),
    );
    let publishing_mutations =
        AtomicMutationStore::with_dispatcher(context.pool.clone(), dispatcher.handle());
    publishing_mutations
        .initialize()
        .await
        .expect("initialize publishing store");
    let mut stream = context
        .service
        .subscribe(
            &principal("prn_owner_human"),
            &room("room_night_wire"),
            Some("0"),
        )
        .await
        .expect("subscription");

    commit_events_with(
        &context.pool,
        &publishing_mutations,
        "room_night_wire",
        "submission_auto_publish",
        1,
        1,
    )
    .await;

    let event = tokio::time::timeout(Duration::from_millis(250), stream.next_frame())
        .await
        .expect("committed event is published promptly")
        .expect("committed event frame");
    assert_eq!(event.id(), Some(1));
    assert_eq!(event.event(), "submission.filing");
}

fn unguarded_create(resource_id: &str, event_number: usize) -> CreateResourceMutation {
    CreateResourceMutation {
        actor_principal_id: principal("prn_owner_human"),
        operation: "room_submission_create".to_owned(),
        idempotency_key: IdempotencyKey::parse(format!("request:{resource_id}"))
            .expect("valid idempotency key"),
        request_fingerprint: RequestFingerprint::from_bytes(resource_id.as_bytes()),
        room_id: room("room_night_wire"),
        resource_id: ResourceId::parse(resource_id).expect("valid resource id"),
        expected_room_revision: None,
        unmatchable_expected_room_revision: None,
        final_room_revision_json_pointer: None,
        state_json: r#"{"status":"filed"}"#.to_owned(),
        occurred_at: "2026-01-01T00:00:00Z".to_owned(),
        events: vec![
            NewEvent::new(
                EventId::parse(format!("evt_{resource_id}.{event_number:04}"))
                    .expect("valid event id"),
                "submission.filing",
                serde_json::json!({
                    "submission_id": resource_id,
                    "step_id": format!("step_{event_number:04}"),
                    "label": format!("Step {event_number}"),
                    "status": "complete",
                })
                .to_string(),
                format!("2026-01-01T00:00:{:02}Z", event_number % 60),
            )
            .expect("valid event"),
        ],
    }
}

#[tokio::test]
async fn atomic_create_batch_wakes_live_dispatch_immediately_after_commit() {
    let context = context().await;
    let dispatcher = EventDispatcher::start(
        context.pool.clone(),
        Arc::new(context.service.clone()),
        Duration::from_secs(5),
    );
    tokio::time::sleep(Duration::from_millis(20)).await;
    let mutations = AtomicMutationStore::with_dispatcher(context.pool.clone(), dispatcher.handle());
    let mut stream = context
        .service
        .subscribe(
            &principal("prn_owner_human"),
            &room("room_night_wire"),
            Some("0"),
        )
        .await
        .expect("live subscription");

    let outcomes = mutations
        .create_resources_atomically(vec![
            unguarded_create("submission_atomic_wake_one", 1),
            unguarded_create("submission_atomic_wake_two", 2),
        ])
        .await
        .expect("atomic batch commit");
    assert_eq!(outcomes.len(), 2);

    let deadline = tokio::time::Instant::now() + Duration::from_millis(250);
    let mut delivered = Vec::new();
    while delivered.len() < 2 {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let frame = tokio::time::timeout(remaining, stream.next_frame())
            .await
            .expect("atomic commit wakes dispatcher")
            .expect("event frame");
        if frame.event() != "heartbeat" {
            delivered.push(frame);
        }
    }
    assert_eq!((delivered[0].id(), delivered[1].id()), (Some(1), Some(2)));
}

#[tokio::test]
async fn finalize_staged_atomic_batch_wakes_live_dispatch_immediately_after_commit() {
    let context = context().await;
    let staged_mutations = AtomicMutationStore::new(context.pool.clone());
    staged_mutations
        .create_resource(unguarded_create("submission_staged_wake", 1))
        .await
        .expect("staged resource commit");
    let dispatcher = EventDispatcher::start(
        context.pool.clone(),
        Arc::new(context.service.clone()),
        Duration::from_secs(5),
    );

    // Wait until the dispatcher has drained the staged event and parked on its
    // long retry timer, so only an explicit finalize wake can deliver promptly.
    let parked_deadline = tokio::time::Instant::now() + Duration::from_millis(250);
    loop {
        let cursor: Option<i64> = sqlx::query_scalar(
            "SELECT last_dispatched_sequence FROM event_dispatch_cursors \
             WHERE room_id = 'room_night_wire'",
        )
        .fetch_optional(&context.pool)
        .await
        .expect("read dispatch cursor");
        if cursor.is_some_and(|value| value >= 1) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < parked_deadline,
            "dispatcher did not drain staged event before deadline"
        );
        tokio::time::sleep(Duration::from_millis(2)).await;
    }

    let mutations = AtomicMutationStore::with_dispatcher(context.pool.clone(), dispatcher.handle());
    let mut stream = context
        .service
        .subscribe(
            &principal("prn_owner_human"),
            &room("room_night_wire"),
            Some("1"),
        )
        .await
        .expect("live subscription after staged event");

    let update = UpdateResourceMutation {
        actor_principal_id: principal("prn_owner_human"),
        room_id: room("room_night_wire"),
        resource_id: ResourceId::parse("submission_staged_wake").expect("staged resource id"),
        expected_room_revision: None,
        final_room_revision_json_pointer: Some("/revision".to_owned()),
        state_json: r#"{"revision":0}"#.to_owned(),
        occurred_at: "2026-01-01T00:00:00Z".to_owned(),
        events: vec![
            NewEvent::new(
                EventId::parse("evt_submission_staged_wake.0002").expect("update event id"),
                "submission.filing",
                serde_json::json!({
                    "submission_id": "submission_staged_wake",
                    "step_id": "step_finalize",
                    "label": "Finalize staged filing",
                    "status": "complete",
                })
                .to_string(),
                "2026-01-01T00:00:00Z",
            )
            .expect("update event"),
        ],
    };
    let revision = mutations
        .finalize_staged_resource_atomically(
            update,
            vec![unguarded_create("submission_finalize_linked", 2)],
        )
        .await
        .expect("staged finalization commit");
    assert_eq!(revision.get(), 3);

    let deadline = tokio::time::Instant::now() + Duration::from_millis(250);
    let mut delivered = Vec::new();
    while delivered.len() < 2 {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let frame = tokio::time::timeout(remaining, stream.next_frame())
            .await
            .expect("staged finalization wake must beat the long retry interval")
            .expect("event frame");
        if frame.event() != "heartbeat" {
            delivered.push(frame);
        }
    }
    assert_eq!(
        (delivered[0].id(), delivered[1].id()),
        (Some(2), Some(3)),
        "finalize must wake dispatch for both update and linked create events"
    );
}

#[tokio::test]
async fn concurrent_commits_are_dispatched_in_durable_room_sequence_order() {
    let context = context().await;
    let faults = DispatchFaultInjector::default();
    faults.fail_next_reads(1);
    let dispatcher = EventDispatcher::start_with_faults(
        context.pool.clone(),
        Arc::new(context.service.clone()),
        Duration::from_millis(5),
        faults,
    );
    let mutations = AtomicMutationStore::with_dispatcher(context.pool.clone(), dispatcher.handle());
    let mut stream = context
        .service
        .subscribe(
            &principal("prn_owner_human"),
            &room("room_night_wire"),
            Some("0"),
        )
        .await
        .expect("subscription");

    let first_store = mutations.clone();
    let second_store = mutations.clone();
    let first = tokio::spawn(async move {
        first_store
            .create_resource(unguarded_create("submission_concurrent_one", 1))
            .await
    });
    let second = tokio::spawn(async move {
        second_store
            .create_resource(unguarded_create("submission_concurrent_two", 2))
            .await
    });
    first.await.expect("first task").expect("first commit");
    second.await.expect("second task").expect("second commit");

    let first = tokio::time::timeout(Duration::from_millis(500), stream.next_frame())
        .await
        .expect("first ordered delivery")
        .expect("first event");
    let second = tokio::time::timeout(Duration::from_millis(500), stream.next_frame())
        .await
        .expect("second ordered delivery")
        .expect("second event");
    assert_eq!((first.id(), second.id()), (Some(1), Some(2)));
    assert_ne!(first.event(), "reset");
    assert_ne!(second.event(), "reset");
}

#[tokio::test]
async fn corrupt_event_in_one_room_does_not_starve_other_room_dispatch() {
    let context = context().await;
    let mut corrupt_room = context
        .service
        .subscribe(
            &principal("prn_owner_human"),
            &room("room_night_wire"),
            Some("0"),
        )
        .await
        .expect("first room live stream");
    let mut healthy_room = context
        .service
        .subscribe(
            &principal("prn_other_human"),
            &room("room_other"),
            Some("0"),
        )
        .await
        .expect("second room live stream");
    commit_events(&context, "room_night_wire", "submission_corrupt_room", 1, 2).await;
    commit_events(&context, "room_other", "submission_healthy_room", 1, 1).await;
    sqlx::query("PRAGMA ignore_check_constraints = ON")
        .execute(&context.pool)
        .await
        .expect("allow fault injection past durable schema checks");
    sqlx::query(
        "UPDATE durable_events SET cause_kind = 'corrupt' \
         WHERE room_id = 'room_night_wire' AND room_sequence = 1",
    )
    .execute(&context.pool)
    .await
    .expect("inject corrupt event in first room");

    let _dispatcher = EventDispatcher::start(
        context.pool.clone(),
        Arc::new(context.service.clone()),
        Duration::from_millis(5),
    );

    let reset_deadline = tokio::time::Instant::now() + Duration::from_millis(250);
    let reset = loop {
        let remaining = reset_deadline.saturating_duration_since(tokio::time::Instant::now());
        let frame = tokio::time::timeout(remaining, corrupt_room.next_frame())
            .await
            .expect("corrupt room is quarantined with reset")
            .expect("corrupt room reset frame");
        if frame.event() != "heartbeat" {
            break frame;
        }
    };
    assert_eq!(reset.event(), "reset");
    assert_eq!(reset.data()["reason"], "sequence_gap");
    let deadline = tokio::time::Instant::now() + Duration::from_millis(250);
    let healthy = loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let frame = tokio::time::timeout(remaining, healthy_room.next_frame())
            .await
            .expect("later room is not starved by corrupt earlier room")
            .expect("healthy room event frame");
        if frame.event() != "heartbeat" {
            break frame;
        }
    };
    assert_eq!(healthy.id(), Some(1));
    assert_eq!(healthy.data()["room_id"], "room_other");

    let deadline = tokio::time::Instant::now() + Duration::from_millis(250);
    loop {
        let cursor: Option<i64> = sqlx::query_scalar(
            "SELECT last_dispatched_sequence FROM event_dispatch_cursors \
             WHERE room_id = 'room_night_wire'",
        )
        .fetch_optional(&context.pool)
        .await
        .expect("read quarantined room cursor");
        if cursor == Some(2) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "corrupt outbox event repeated instead of releasing later events: {cursor:?}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn dispatcher_labels_internal_missing_sequence_as_sequence_gap() {
    let context = context().await;
    commit_events(&context, "room_night_wire", "submission_dispatch_gap", 1, 3).await;
    sqlx::query(
        "INSERT INTO event_dispatch_cursors (room_id, last_dispatched_sequence) \
         VALUES ('room_night_wire', 1)",
    )
    .execute(&context.pool)
    .await
    .expect("seed durable dispatcher cursor");
    let mut stream = context
        .service
        .subscribe(
            &principal("prn_owner_human"),
            &room("room_night_wire"),
            Some("3"),
        )
        .await
        .expect("live stream at current event watermark");
    sqlx::query(
        "DELETE FROM durable_events \
         WHERE room_id = 'room_night_wire' AND room_sequence = 2",
    )
    .execute(&context.pool)
    .await
    .expect("inject internal durable sequence gap");

    let _dispatcher = EventDispatcher::start(
        context.pool.clone(),
        Arc::new(context.service.clone()),
        Duration::from_millis(5),
    );
    let reset = tokio::time::timeout(Duration::from_millis(250), stream.next_frame())
        .await
        .expect("internal gap reset is dispatched")
        .expect("internal gap reset frame");
    assert_eq!(reset.event(), "reset");
    assert_eq!(reset.data()["reason"], "sequence_gap");

    let deadline = tokio::time::Instant::now() + Duration::from_millis(250);
    loop {
        let cursor: i64 = sqlx::query_scalar(
            "SELECT last_dispatched_sequence FROM event_dispatch_cursors \
             WHERE room_id = 'room_night_wire'",
        )
        .fetch_one(&context.pool)
        .await
        .expect("read recovered gap cursor");
        if cursor == 3 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "internal gap did not converge: {cursor}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn post_commit_read_failure_retries_from_the_durable_dispatch_cursor() {
    let context = context().await;
    let faults = DispatchFaultInjector::default();
    faults.fail_next_reads(1);
    let _dispatcher = EventDispatcher::start_with_faults(
        context.pool.clone(),
        Arc::new(context.service.clone()),
        Duration::from_millis(5),
        faults.clone(),
    );
    // Deliberately omit the wake handle: periodic durable polling must recover
    // even if a request is cancelled immediately after SQLite commits.
    let mutations = AtomicMutationStore::new(context.pool.clone());
    let mut stream = context
        .service
        .subscribe(
            &principal("prn_owner_human"),
            &room("room_night_wire"),
            Some("0"),
        )
        .await
        .expect("subscription");

    mutations
        .create_resource(unguarded_create("submission_retry_dispatch", 1))
        .await
        .expect("commit is independent of publication read");
    let frame = tokio::time::timeout(Duration::from_millis(500), stream.next_frame())
        .await
        .expect("dispatcher retries durable read")
        .expect("event frame");
    assert_eq!(frame.id(), Some(1));
    assert_eq!(faults.remaining_reads(), 0);
    let cursor: i64 = sqlx::query_scalar(
        "SELECT last_dispatched_sequence FROM event_dispatch_cursors WHERE room_id = 'room_night_wire'",
    )
    .fetch_one(&context.pool)
    .await
    .expect("durable dispatch cursor");
    assert_eq!(cursor, 1);
}

#[tokio::test]
async fn large_retained_replay_is_incremental_and_never_mislabeled_expired() {
    let context = context().await;
    commit_events(&context, "room_night_wire", "submission_replay_cap", 1, 7).await;

    let service = SseService::with_limits(
        EventStore::new(context.pool.clone()),
        Duration::from_millis(50),
        Arc::new(FixedClock),
        SseLimits {
            replay_event_cap: 2,
            replay_byte_cap: 1_000,
            subscriber_cap: 8,
        },
    );
    let mut stream = service
        .subscribe(
            &principal("prn_owner_human"),
            &room("room_night_wire"),
            Some("0"),
        )
        .await
        .expect("retained replay opens");

    for expected in 1..=7 {
        let frame = stream.next_frame().await.expect("retained event frame");
        assert_eq!(frame.id(), Some(expected));
        assert_eq!(frame.event(), "submission.filing");
    }
    let heartbeat = stream.next_frame().await.expect("stream stays live");
    assert_eq!(heartbeat.event(), "heartbeat");
}

#[tokio::test]
async fn single_event_larger_than_replay_page_emits_terminal_snapshot_reset() {
    let context = context().await;
    commit_events(
        &context,
        "room_night_wire",
        "submission_oversized_replay",
        1,
        1,
    )
    .await;
    let service = SseService::with_limits(
        EventStore::new(context.pool.clone()),
        Duration::from_millis(50),
        Arc::new(FixedClock),
        SseLimits {
            replay_event_cap: 8,
            replay_byte_cap: 1,
            subscriber_cap: 8,
        },
    );
    let mut stream = service
        .subscribe(
            &principal("prn_owner_human"),
            &room("room_night_wire"),
            Some("0"),
        )
        .await
        .expect("oversized durable event opens a terminal stream");

    let reset = stream
        .next_frame()
        .await
        .expect("oversized replay requires a snapshot reset");
    assert_eq!(reset.event(), "reset");
    assert_eq!(reset.data()["reason"], "sequence_gap");
    assert!(stream.next_frame().await.is_none());
}

#[tokio::test]
async fn subscriber_cap_fails_closed() {
    let context = context().await;
    let service = SseService::with_limits(
        EventStore::new(context.pool.clone()),
        Duration::from_millis(5),
        Arc::new(FixedClock),
        SseLimits {
            replay_event_cap: 8,
            replay_byte_cap: 1_000_000,
            subscriber_cap: 1,
        },
    );
    let first = service
        .subscribe(
            &principal("prn_owner_human"),
            &room("room_night_wire"),
            Some("0"),
        )
        .await
        .expect("first subscriber fits cap");
    let second = service
        .subscribe(
            &principal("prn_owner_human"),
            &room("room_night_wire"),
            Some("0"),
        )
        .await;
    assert!(matches!(second, Err(SubscribeError::SubscriberLimit)));
    drop(first);
}

#[tokio::test]
async fn heartbeat_deadline_is_not_postponed_by_ready_durable_events() {
    let context = context().await;
    let service = SseService::with_timing(
        EventStore::new(context.pool.clone()),
        Duration::from_millis(5),
        Arc::new(FixedClock),
    );
    let mut stream = service
        .subscribe(
            &principal("prn_owner_human"),
            &room("room_night_wire"),
            Some("0"),
        )
        .await
        .expect("subscription");
    commit_events(&context, "room_night_wire", "submission_heartbeat", 1, 1).await;
    let event = EventStore::new(context.pool.clone())
        .committed_after(&room("room_night_wire"), 0)
        .await
        .expect("committed event")
        .pop()
        .expect("one event");
    assert_eq!(
        service.publish_committed(event),
        PublishDisposition::Delivered
    );
    tokio::time::sleep(Duration::from_millis(10)).await;

    let heartbeat = stream.next_frame().await.expect("due heartbeat");
    assert_eq!(heartbeat.event(), "heartbeat");
    let deadline = tokio::time::Instant::now() + Duration::from_millis(100);
    let event = loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let frame = tokio::time::timeout(remaining, stream.next_frame())
            .await
            .expect("queued event is not starved by fixed cadence")
            .expect("queued durable event");
        if frame.event() != "heartbeat" {
            break frame;
        }
    };
    assert_eq!(event.id(), Some(1));
}

async fn assert_public_reset_response(response: axum::response::Response, reason: &str) {
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "mid-handoff reset must stay inside the SSE protocol"
    );
    assert_eq!(
        response.headers().get(CONTENT_TYPE),
        Some(&axum::http::HeaderValue::from_static("text/event-stream"))
    );
    let body = tokio::time::timeout(Duration::from_secs(1), response.into_body().collect())
        .await
        .expect("reset stream closes after its terminal frame")
        .expect("read reset stream")
        .to_bytes();
    let body = String::from_utf8(body.to_vec()).expect("UTF-8 SSE body");
    assert!(body.starts_with("event: reset\ndata: "), "{body}");
    assert!(body.contains(&format!("\"reason\":\"{reason}\"")), "{body}");
    assert!(
        body.contains("\"snapshot_url\":\"/api/v1/rooms/room_night_wire/snapshot\""),
        "{body}"
    );
}

#[tokio::test]
async fn public_http_sse_emits_authorization_reset_when_access_changes_mid_handoff() {
    let (app, service, cookie) = authenticated_public_sse("mid_auth_reset").await;
    let completed = Arc::new(AtomicBool::new(false));
    let request_completed = Arc::clone(&completed);
    let request = tokio::spawn(async move {
        let response = app
            .oneshot(public_sse_request(&cookie))
            .await
            .expect("public SSE response");
        request_completed.store(true, Ordering::Release);
        response
    });

    let signaling_service = service.clone();
    let signaling_completed = Arc::clone(&completed);
    let signal = tokio::spawn(async move {
        while !signaling_completed.load(Ordering::Acquire) {
            if signaling_service
                .authorization_changed(&room("room_night_wire"), &principal("prn_owner_human"))
                == 1
            {
                return;
            }
            tokio::task::yield_now().await;
        }
        panic!("subscription completed before the mid-handoff authorization reset");
    });

    let response = request.await.expect("request task");
    signal.await.expect("authorization reset task");
    assert_public_reset_response(response, "authorization_changed").await;
}

#[tokio::test]
async fn public_http_sse_emits_room_reset_when_dispatch_resets_mid_handoff() {
    let (app, service, cookie) = authenticated_public_sse("mid_room_reset").await;
    let completed = Arc::new(AtomicBool::new(false));
    let request_completed = Arc::clone(&completed);
    let request = tokio::spawn(async move {
        let response = app
            .oneshot(public_sse_request(&cookie))
            .await
            .expect("public SSE response");
        request_completed.store(true, Ordering::Release);
        response
    });

    let signaling_completed = Arc::clone(&completed);
    let signal = tokio::spawn(async move {
        while !signaling_completed.load(Ordering::Acquire) {
            let _ = CommittedEventPublisher::reset_room(
                &service,
                &room("room_night_wire"),
                ReplayReset::SequenceGap,
            );
            tokio::task::yield_now().await;
        }
    });

    let response = request.await.expect("request task");
    signal.await.expect("room reset task");
    assert_public_reset_response(response, "sequence_gap").await;
}

#[tokio::test]
async fn public_http_sse_handler_authenticates_scopes_and_streams_frames() {
    let context = context().await;
    commit_events(&context, "room_night_wire", "submission_http", 1, 1).await;
    let app_home = std::env::temp_dir().join(format!("terminalq-sse-http-{}", std::process::id()));
    let secret = "a".repeat(64);
    let auth = AuthState::from_bootstrap_secret(&secret, Mode::Synthetic);
    let http_service = SseService::with_limits(
        EventStore::new(context.pool.clone()),
        Duration::from_millis(50),
        Arc::new(FixedClock),
        SseLimits {
            replay_event_cap: 2,
            replay_byte_cap: 1_000,
            subscriber_cap: 2,
        },
    );
    let app = router_with_auth_and_sse(
        AppConfig::new(&app_home, Mode::Synthetic),
        LiveDependencies::default(),
        auth,
        http_service.clone(),
    );

    let unauthorized = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/rooms/room_night_wire/events")
                .header(HOST, "127.0.0.1:7313")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("unauthorized response");
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);

    for unauthenticated_uri in [
        "/api/v1/rooms/room_night_wire/events?cursor=secret",
        "/api/v1/rooms/%FF/events",
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(unauthenticated_uri)
                    .header(HOST, "127.0.0.1:7313")
                    .body(Body::empty())
                    .expect("unauthenticated malformed request"),
            )
            .await
            .expect("unauthenticated malformed response");
        assert_eq!(
            response.status(),
            StatusCode::UNAUTHORIZED,
            "path and query validation must not precede authentication"
        );
        let problem: serde_json::Value = serde_json::from_slice(
            &response
                .into_body()
                .collect()
                .await
                .expect("unauthorized problem body")
                .to_bytes(),
        )
        .expect("RFC 9457 unauthorized JSON");
        assert_eq!(problem["code"], "unauthorized");
    }

    let bootstrap = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/session/bootstrap")
                .header(HOST, "127.0.0.1:7313")
                .header(ORIGIN, "http://127.0.0.1:7313")
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(format!(r#"{{"secret":"{secret}"}}"#)))
                .expect("bootstrap request"),
        )
        .await
        .expect("bootstrap response");
    assert_eq!(bootstrap.status(), StatusCode::OK);
    let cookie = bootstrap
        .headers()
        .get(SET_COOKIE)
        .expect("session cookie")
        .to_str()
        .expect("ASCII cookie")
        .split(';')
        .next()
        .expect("cookie pair")
        .to_owned();

    let invalid_query = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/rooms/room_night_wire/events?cursor=secret")
                .header(HOST, "127.0.0.1:7313")
                .header(COOKIE, &cookie)
                .body(Body::empty())
                .expect("authenticated query request"),
        )
        .await
        .expect("authenticated query response");
    assert_eq!(invalid_query.status(), StatusCode::BAD_REQUEST);
    let query_problem: serde_json::Value = serde_json::from_slice(
        &invalid_query
            .into_body()
            .collect()
            .await
            .expect("query problem body")
            .to_bytes(),
    )
    .expect("RFC 9457 query problem JSON");
    assert_eq!(query_problem["code"], "validation_error");
    assert_eq!(query_problem["errors"][0]["field"], "$query");

    let forbidden_room = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/rooms/room_other/events")
                .header(HOST, "127.0.0.1:7313")
                .header(COOKIE, &cookie)
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("forbidden room response");
    assert_eq!(forbidden_room.status(), StatusCode::FORBIDDEN);
    let forbidden_problem: serde_json::Value = serde_json::from_slice(
        &forbidden_room
            .into_body()
            .collect()
            .await
            .expect("forbidden body")
            .to_bytes(),
    )
    .expect("forbidden problem JSON");
    assert_eq!(forbidden_problem["code"], "forbidden");
    assert_eq!(
        forbidden_problem["detail"],
        "Request host, origin or authorization is not permitted."
    );
    assert_eq!(forbidden_problem["instance"], "/api/v1/rooms/events");
    assert!(forbidden_problem.get("errors").is_none());

    for invalid_path in [
        "/api/v1/rooms/room/events",
        "/api/v1/rooms/room_/events",
        "/api/v1/rooms/room_bad%22private-marker/events",
        "/api/v1/rooms/%FF/events",
    ] {
        let invalid = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(invalid_path)
                    .header(HOST, "127.0.0.1:7313")
                    .header(COOKIE, &cookie)
                    .body(Body::empty())
                    .expect("invalid room request"),
            )
            .await
            .expect("invalid room response");
        assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
        let body = invalid
            .into_body()
            .collect()
            .await
            .expect("validation body")
            .to_bytes();
        let problem: serde_json::Value =
            serde_json::from_slice(&body).expect("validation problem JSON");
        assert_eq!(problem["code"], "validation_error");
        assert_eq!(problem["instance"], "/api/v1/rooms/events");
        assert!(!String::from_utf8_lossy(&body).contains("private-marker"));
    }

    let missing = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/rooms/room_missing/events")
                .header(HOST, "127.0.0.1:7313")
                .header(COOKIE, &cookie)
                .body(Body::empty())
                .expect("missing room request"),
        )
        .await
        .expect("missing room response");
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    let missing_problem: serde_json::Value = serde_json::from_slice(
        &missing
            .into_body()
            .collect()
            .await
            .expect("missing body")
            .to_bytes(),
    )
    .expect("not-found problem JSON");
    assert_eq!(missing_problem["code"], "room_not_found");
    assert_eq!(
        missing_problem["detail"],
        "The requested resource is not available."
    );
    assert!(missing_problem.get("errors").is_none());

    let held_one = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/rooms/room_night_wire/events")
                .header(HOST, "127.0.0.1:7313")
                .header(COOKIE, &cookie)
                .header("last-event-id", "1")
                .body(Body::empty())
                .expect("held stream request"),
        )
        .await
        .expect("first held stream");
    let held_two = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/rooms/room_night_wire/events")
                .header(HOST, "127.0.0.1:7313")
                .header(COOKIE, &cookie)
                .header("last-event-id", "1")
                .body(Body::empty())
                .expect("held stream request"),
        )
        .await
        .expect("second held stream");
    let unavailable = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/rooms/room_night_wire/events")
                .header(HOST, "127.0.0.1:7313")
                .header(COOKIE, &cookie)
                .header("last-event-id", "1")
                .body(Body::empty())
                .expect("over-cap request"),
        )
        .await
        .expect("over-cap response");
    assert_eq!(unavailable.status(), StatusCode::SERVICE_UNAVAILABLE);
    let unavailable_problem: serde_json::Value = serde_json::from_slice(
        &unavailable
            .into_body()
            .collect()
            .await
            .expect("unavailable body")
            .to_bytes(),
    )
    .expect("unavailable problem JSON");
    assert_eq!(unavailable_problem["code"], "store_unavailable");
    assert_eq!(
        unavailable_problem["detail"],
        "The store is temporarily unavailable."
    );
    assert!(unavailable_problem.get("errors").is_none());
    drop((held_one, held_two));

    let mut response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/rooms/room_night_wire/events")
                .header(HOST, "127.0.0.1:7313")
                .header(COOKIE, &cookie)
                .header("last-event-id", "0")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("SSE response");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("text/event-stream")
    );
    let frame = response
        .body_mut()
        .frame()
        .await
        .expect("stream body frame")
        .expect("stream body result")
        .into_data()
        .expect("data frame");
    let frame = std::str::from_utf8(&frame).expect("UTF-8 SSE frame");
    assert!(frame.starts_with("id: 1\nevent: submission.filing\ndata: "));
    assert!(frame.ends_with("\n\n"));
    drop(response);

    let mut slow_response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/rooms/room_night_wire/events")
                .header(HOST, "127.0.0.1:7313")
                .header(COOKIE, &cookie)
                .header("last-event-id", "1")
                .body(Body::empty())
                .expect("slow stream request"),
        )
        .await
        .expect("slow stream response");
    assert_eq!(slow_response.status(), StatusCode::OK);
    commit_events(
        &context,
        "room_night_wire",
        "submission_http_overflow",
        2,
        65,
    )
    .await;
    let events = EventStore::new(context.pool.clone())
        .committed_after(&room("room_night_wire"), 1)
        .await
        .expect("overflow events");
    for event in events {
        http_service.publish_committed(event);
    }
    let reset = slow_response
        .body_mut()
        .frame()
        .await
        .expect("overflow reset body frame")
        .expect("overflow reset result")
        .into_data()
        .expect("overflow reset data");
    assert!(
        std::str::from_utf8(&reset)
            .expect("reset UTF-8")
            .contains("\"reason\":\"queue_overflow\"")
    );
    assert!(
        slow_response.body_mut().frame().await.is_none(),
        "transport polls the reset stream to completion before buffered bytes are lost"
    );
    drop(slow_response);

    let mut reconnect = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/rooms/room_night_wire/events")
                .header(HOST, "127.0.0.1:7313")
                .header(COOKIE, cookie)
                .header("last-event-id", "1")
                .body(Body::empty())
                .expect("reconnect request"),
        )
        .await
        .expect("reconnect response");
    let reset = reconnect
        .body_mut()
        .frame()
        .await
        .expect("pending reset frame")
        .expect("pending reset result")
        .into_data()
        .expect("pending reset data");
    assert!(
        std::str::from_utf8(&reset)
            .expect("reset UTF-8")
            .contains("\"reason\":\"queue_overflow\"")
    );
}

#[tokio::test]
async fn public_http_sse_maps_store_and_corrupt_replay_failures_to_503() {
    let context = context().await;
    commit_events(&context, "room_night_wire", "submission_http_corrupt", 1, 1).await;
    sqlx::query("PRAGMA ignore_check_constraints = ON")
        .execute(&context.pool)
        .await
        .expect("enable corruption fixture");
    sqlx::query(
        "UPDATE room_mutation_heads SET last_event_sequence = -1 \
         WHERE room_id = 'room_night_wire'",
    )
    .execute(&context.pool)
    .await
    .expect("corrupt replay watermark");

    let secret = "b".repeat(64);
    let auth = AuthState::from_bootstrap_secret(&secret, Mode::Synthetic);
    let app = router_with_auth_and_sse(
        production_config("http-store-unavailable"),
        LiveDependencies::default(),
        auth,
        SseService::with_timing(
            EventStore::new(context.pool.clone()),
            Duration::from_millis(50),
            Arc::new(FixedClock),
        ),
    );
    let bootstrap = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/session/bootstrap")
                .header(HOST, "127.0.0.1:7313")
                .header(ORIGIN, "http://127.0.0.1:7313")
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(format!(r#"{{"secret":"{secret}"}}"#)))
                .expect("bootstrap request"),
        )
        .await
        .expect("bootstrap response");
    let cookie = bootstrap
        .headers()
        .get(SET_COOKIE)
        .expect("session cookie")
        .to_str()
        .expect("ASCII cookie")
        .split(';')
        .next()
        .expect("cookie pair")
        .to_owned();

    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/rooms/room_night_wire/events")
                .header(HOST, "127.0.0.1:7313")
                .header(COOKIE, cookie)
                .header("last-event-id", "0")
                .body(Body::empty())
                .expect("SSE request"),
        )
        .await
        .expect("SSE problem response");
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let problem: serde_json::Value = serde_json::from_slice(
        &response
            .into_body()
            .collect()
            .await
            .expect("problem body")
            .to_bytes(),
    )
    .expect("UnavailableProblem JSON");
    assert_eq!(problem["status"], 503);
    assert_eq!(problem["code"], "store_unavailable");
    assert_eq!(problem["instance"], "/api/v1/rooms/events");
    assert_eq!(problem["detail"], "The store is temporarily unavailable.");
    assert!(problem.get("errors").is_none());
}
