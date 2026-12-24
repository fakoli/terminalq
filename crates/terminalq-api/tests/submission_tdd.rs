use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::header::{CONTENT_TYPE, COOKIE, HOST, ORIGIN, SET_COOKIE};
use axum::http::{Method, Request, StatusCode};
use serde_json::{Value, json};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use terminalq_api::auth::{AuthState, SessionPrincipal};
use terminalq_api::config::{AppConfig, Mode};
use terminalq_api::health::LiveDependencies;
use terminalq_api::server::router_with_auth_and_submission;
use terminalq_domain::room::RoomId;
use terminalq_runtime::submission::{
    NIGHT_WIRE_STARTER_PROMPT, NightWireSubmissionService, SubmissionMode,
};
use terminalq_store::tx::AtomicMutationStore;
use tower::ServiceExt;

const INITIAL_MIGRATION: &str = include_str!("../../terminalq-store/migrations/0001_initial.sql");
const CONTRACT_EXAMPLE: &str = include_str!("../../../contracts/examples/submission.json");
const SECRET: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

async fn initialized_store() -> AtomicMutationStore {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(":memory:")
                .foreign_keys(true),
        )
        .await
        .expect("open test store");
    sqlx::raw_sql(INITIAL_MIGRATION)
        .execute(&pool)
        .await
        .expect("apply schema");
    for (id, name) in [
        ("prn_owner_human", "Demo Owner"),
        ("prn_outsider_human", "Outsider"),
    ] {
        sqlx::query(
            "INSERT INTO principals (id, kind, display_name, created_at) VALUES (?, 'human', ?, '2026-01-10T09:00:00Z')",
        )
        .bind(id)
        .bind(name)
        .execute(&pool)
        .await
        .expect("seed principal");
    }
    for (id, title) in [
        ("room_night_wire", "Night Wire"),
        ("room_other", "Other room"),
    ] {
        sqlx::query(
            "INSERT INTO rooms (id, owner_principal_id, title, created_at) VALUES (?, 'prn_owner_human', ?, '2026-01-10T09:00:00Z')",
        )
        .bind(id)
        .bind(title)
        .execute(&pool)
        .await
        .expect("seed room");
    }
    let store = AtomicMutationStore::new(pool);
    store.initialize().await.expect("initialize store");
    store
}

async fn authenticated_app(principal: SessionPrincipal) -> (Router, AtomicMutationStore, String) {
    let store = initialized_store().await;
    let auth = AuthState::from_bootstrap_secret_for_principal(SECRET, Mode::Synthetic, principal);
    let service = NightWireSubmissionService::new(store.clone(), SubmissionMode::Synthetic);
    let app = router_with_auth_and_submission(
        AppConfig::new(
            std::env::temp_dir().join("tq-api-submission-test"),
            Mode::Synthetic,
        ),
        LiveDependencies::default(),
        auth,
        service,
    );
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/session/bootstrap")
                .header(HOST, "127.0.0.1:7313")
                .header(ORIGIN, "http://127.0.0.1:7313")
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(format!(r#"{{"secret":"{SECRET}"}}"#)))
                .unwrap(),
        )
        .await
        .expect("bootstrap response");
    assert_eq!(response.status(), StatusCode::OK);
    let cookie = response
        .headers()
        .get(SET_COOKIE)
        .expect("session cookie")
        .to_str()
        .expect("cookie header")
        .split(';')
        .next()
        .expect("cookie pair")
        .to_string();
    (app, store, cookie)
}

fn owner() -> SessionPrincipal {
    SessionPrincipal {
        principal_id: "prn_owner_human",
        kind: "human",
        display_name: "Demo Owner",
        role: "owner",
        owner_principal_id: None,
    }
}

fn outsider() -> SessionPrincipal {
    SessionPrincipal {
        principal_id: "prn_outsider_human",
        kind: "human",
        display_name: "Outsider",
        role: "member",
        owner_principal_id: None,
    }
}

async fn submit(
    app: Router,
    cookie: &str,
    room: &str,
    body: impl Into<Body>,
) -> (StatusCode, Value) {
    let response = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/v1/rooms/{room}/submissions"))
                .header(HOST, "127.0.0.1:7313")
                .header(ORIGIN, "http://127.0.0.1:7313")
                .header(CONTENT_TYPE, "application/json")
                .header(COOKIE, cookie)
                .body(body.into())
                .unwrap(),
        )
        .await
        .expect("submission response");
    let status = response.status();
    let body = to_bytes(response.into_body(), 64 * 1024)
        .await
        .expect("response body");
    let value = serde_json::from_slice(&body).expect("JSON response");
    (status, value)
}

fn request(prompt: &str, key: &str, expected_revision: Value) -> Body {
    Body::from(
        json!({
            "prompt": prompt,
            "idempotency_key": key,
            "expected_revision": expected_revision,
        })
        .to_string(),
    )
}

async fn assert_room_unchanged(store: &AtomicMutationStore, room: &str) {
    let room = RoomId::parse(room).expect("room id");
    assert_eq!(store.room_revision(&room).await.expect("revision").get(), 0);
    assert!(
        store
            .committed_events(&room, 0)
            .await
            .expect("events")
            .is_empty()
    );
}

#[tokio::test]
async fn route_returns_the_exact_frozen_submission_result_and_replays_without_writes() {
    let (app, store, cookie) = authenticated_app(owner()).await;
    let body = request(NIGHT_WIRE_STARTER_PROMPT, "route-key:0001", json!(0));
    let (status, first) = submit(app.clone(), &cookie, "room_night_wire", body).await;
    assert_eq!(status, StatusCode::OK);
    let mut example: Value = serde_json::from_str(CONTRACT_EXAMPLE).expect("contract example");
    example["revision"] = json!(4);
    assert_eq!(
        first, example,
        "response must match the frozen contract example"
    );

    let room = RoomId::parse("room_night_wire").unwrap();
    let revision = store.room_revision(&room).await.unwrap();
    let event_count = store.committed_events(&room, 0).await.unwrap().len();
    let replay_body = request(NIGHT_WIRE_STARTER_PROMPT, "route-key:0001", json!(0));
    let (replay_status, replay) = submit(app, &cookie, "room_night_wire", replay_body).await;
    assert_eq!(replay_status, StatusCode::OK);
    assert_eq!(replay, first);
    assert_eq!(store.room_revision(&room).await.unwrap(), revision);
    assert_eq!(
        store.committed_events(&room, 0).await.unwrap().len(),
        event_count
    );
}

#[tokio::test]
async fn route_rejects_unauthorized_principal_and_room_mismatch_without_writes() {
    let (outsider_app, outsider_store, outsider_cookie) = authenticated_app(outsider()).await;
    let (status, problem) = submit(
        outsider_app,
        &outsider_cookie,
        "room_night_wire",
        request(NIGHT_WIRE_STARTER_PROMPT, "route-key:0002", json!(0)),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(problem["code"], "forbidden");
    assert_room_unchanged(&outsider_store, "room_night_wire").await;

    let (owner_app, owner_store, owner_cookie) = authenticated_app(owner()).await;
    let (status, problem) = submit(
        owner_app,
        &owner_cookie,
        "room_other",
        request(NIGHT_WIRE_STARTER_PROMPT, "route-key:0003", json!(0)),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(problem["code"], "room_not_found");
    assert_room_unchanged(&owner_store, "room_other").await;
    assert_room_unchanged(&owner_store, "room_night_wire").await;
}

#[tokio::test]
async fn route_rejects_stale_revision_and_conflicting_key_reuse_without_writes() {
    let (stale_app, stale_store, stale_cookie) = authenticated_app(owner()).await;
    let (status, problem) = submit(
        stale_app,
        &stale_cookie,
        "room_night_wire",
        request(NIGHT_WIRE_STARTER_PROMPT, "route-key:0004", json!(1)),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(problem["code"], "stale_revision");
    assert_room_unchanged(&stale_store, "room_night_wire").await;

    let (app, store, cookie) = authenticated_app(owner()).await;
    let (first_status, _) = submit(
        app.clone(),
        &cookie,
        "room_night_wire",
        request(NIGHT_WIRE_STARTER_PROMPT, "route-key:0005", json!(0)),
    )
    .await;
    assert_eq!(first_status, StatusCode::OK);
    let room = RoomId::parse("room_night_wire").unwrap();
    let revision = store.room_revision(&room).await.unwrap();
    let event_count = store.committed_events(&room, 0).await.unwrap().len();
    let (conflict_status, problem) = submit(
        app,
        &cookie,
        "room_night_wire",
        request(
            "Summarize the synthetic Night Wire filing and preserve dissent.",
            "route-key:0005",
            json!(0),
        ),
    )
    .await;
    assert_eq!(conflict_status, StatusCode::CONFLICT);
    assert_eq!(problem["code"], "conflicting_idempotency_key");
    assert_eq!(store.room_revision(&room).await.unwrap(), revision);
    assert_eq!(
        store.committed_events(&room, 0).await.unwrap().len(),
        event_count
    );
}

#[tokio::test]
async fn explicit_null_and_malformed_json_return_safe_typed_validation_problems() {
    let (app, store, cookie) = authenticated_app(owner()).await;
    let (null_status, null_problem) = submit(
        app.clone(),
        &cookie,
        "room_night_wire",
        request(NIGHT_WIRE_STARTER_PROMPT, "route-key:0006", Value::Null),
    )
    .await;
    assert_eq!(null_status, StatusCode::BAD_REQUEST);
    assert_eq!(null_problem["code"], "validation_error");
    assert_eq!(null_problem["errors"][0]["field"], "expected_revision");
    assert_eq!(null_problem["errors"][0]["code"], "invalid_type");

    let (malformed_status, malformed_problem) =
        submit(app, &cookie, "room_night_wire", Body::from("{not-json")).await;
    assert_eq!(malformed_status, StatusCode::BAD_REQUEST);
    assert_eq!(malformed_problem["code"], "validation_error");
    assert_eq!(malformed_problem["errors"][0]["field"], "$body");
    assert_eq!(malformed_problem["errors"][0]["code"], "invalid_json");
    assert_room_unchanged(&store, "room_night_wire").await;
}
