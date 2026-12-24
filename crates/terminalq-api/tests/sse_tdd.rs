use axum::body::Body;
use axum::http::header::{CONTENT_TYPE, COOKIE, HOST, ORIGIN, SET_COOKIE};
use axum::http::{Method, Request, StatusCode};
use chrono::{DateTime, Utc};
use http_body_util::BodyExt;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;
use terminalq_api::auth::AuthState;
use terminalq_api::config::{AppConfig, Mode};
use terminalq_api::health::LiveDependencies;
use terminalq_api::server::router_with_auth_and_sse;
use terminalq_api::sse::{PublishDisposition, SseLimits, SseService, SubscribeError, UtcClock};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::{EventId, IdempotencyKey};
use terminalq_domain::room::{ResourceId, RoomId};
use terminalq_store::events::{EventStore, EventStoreError};
use terminalq_store::idempotency::RequestFingerprint;
use terminalq_store::tx::{AtomicMutationStore, CreateResourceMutation, NewEvent};
use tower::ServiceExt;

const INITIAL_MIGRATION: &str = include_str!("../../terminalq-store/migrations/0001_initial.sql");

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

fn principal(value: &str) -> PrincipalId {
    PrincipalId::parse(value).expect("valid principal id")
}

fn room(value: &str) -> RoomId {
    RoomId::parse(value).expect("valid room id")
}

async fn commit_events(
    context: &TestContext,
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
    let expected_revision = context
        .mutations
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
    context
        .mutations
        .create_resource(CreateResourceMutation {
            actor_principal_id: principal(actor_principal_id),
            operation: "room_submission_create".to_owned(),
            idempotency_key: IdempotencyKey::parse(format!("request:{resource_id}"))
                .expect("valid idempotency key"),
            request_fingerprint: RequestFingerprint::from_bytes(resource_id.as_bytes()),
            room_id,
            resource_id: ResourceId::parse(resource_id).expect("valid resource id"),
            expected_room_revision: Some(expected_revision),
            state_json: r#"{"status":"filed"}"#.to_owned(),
            occurred_at: "2026-01-01T00:00:00Z".to_owned(),
            events,
        })
        .await
        .expect("commit resource and events");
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
async fn generated_overflow_reset_survives_disconnect_before_delivery_ack() {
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
async fn replay_event_and_byte_caps_reset_without_materializing_unbounded_history() {
    let context = context().await;
    commit_events(&context, "room_night_wire", "submission_replay_cap", 1, 3).await;

    for limits in [
        SseLimits {
            replay_event_cap: 2,
            replay_byte_cap: 1_000_000,
            subscriber_cap: 8,
        },
        SseLimits {
            replay_event_cap: 8,
            replay_byte_cap: 1,
            subscriber_cap: 8,
        },
    ] {
        let service = SseService::with_limits(
            EventStore::new(context.pool.clone()),
            Duration::from_millis(5),
            Arc::new(FixedClock),
            limits,
        );
        let mut stream = service
            .subscribe(
                &principal("prn_owner_human"),
                &room("room_night_wire"),
                Some("0"),
            )
            .await
            .expect("over-cap replay returns a reset stream");
        let reset = stream.next_frame().await.expect("bounded replay reset");
        assert_eq!(reset.event(), "reset");
        assert_eq!(reset.data()["reason"], "replay_expired");
    }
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
    let event = stream.next_frame().await.expect("queued durable event");
    assert_eq!(event.id(), Some(1));
}

#[tokio::test]
async fn public_http_sse_handler_authenticates_scopes_and_streams_frames() {
    let context = context().await;
    commit_events(&context, "room_night_wire", "submission_http", 1, 1).await;
    let app_home = std::env::temp_dir().join(format!("terminalq-sse-http-{}", std::process::id()));
    let secret = "a".repeat(64);
    let auth = AuthState::from_bootstrap_secret(&secret, Mode::Synthetic);
    let app = router_with_auth_and_sse(
        AppConfig::new(&app_home, Mode::Synthetic),
        LiveDependencies::default(),
        auth,
        context.service.clone(),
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
        context.service.publish_committed(event);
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
