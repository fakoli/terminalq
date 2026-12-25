use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, COOKIE, HOST, ORIGIN, SET_COOKIE};
use axum::http::{Method, Request, StatusCode};
use serde_json::{Value, json};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use terminalq_api::auth::{AuthState, SessionPrincipal};
use terminalq_api::config::{AppConfig, Mode};
use terminalq_api::health::LiveDependencies;
use terminalq_api::server::router_with_auth;
use terminalq_api::submission::SubmissionResult;
use terminalq_domain::room::RoomId;
use terminalq_runtime::submission::NIGHT_WIRE_STARTER_PROMPT;
use terminalq_store::tx::AtomicMutationStore;
use tower::ServiceExt;

const INITIAL_MIGRATION: &str = include_str!("../../terminalq-store/migrations/0001_initial.sql");
const EVENT_DISPATCH_MIGRATION: &str =
    include_str!("../../terminalq-store/migrations/0003_event_dispatch_cursors.sql");
const CONTRACT_EXAMPLE: &str = include_str!("../../../contracts/examples/submission.json");
const SECRET: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TestApp {
    app: Router,
    store: AtomicMutationStore,
    cookie: String,
    root: PathBuf,
}

async fn initialized_store(path: &Path) -> AtomicMutationStore {
    std::fs::create_dir_all(path.parent().expect("mode directory")).expect("create mode directory");
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(path)
                .create_if_missing(true)
                .foreign_keys(true),
        )
        .await
        .expect("open test store");
    sqlx::raw_sql(INITIAL_MIGRATION)
        .execute(&pool)
        .await
        .expect("apply schema");
    sqlx::raw_sql(EVENT_DISPATCH_MIGRATION)
        .execute(&pool)
        .await
        .expect("apply event dispatch schema");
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

async fn authenticated_app(principal: SessionPrincipal, mode: Mode) -> TestApp {
    let nonce = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "terminalq-api-submission-{}-{nonce}",
        std::process::id()
    ));
    let config = AppConfig::new(&root, mode);
    std::fs::create_dir_all(&config.synthetic_root).expect("create synthetic mode root");
    std::fs::create_dir_all(&config.live_root).expect("create live mode root");
    let store = initialized_store(&config.store_path()).await;
    let auth = AuthState::from_bootstrap_secret_for_principal(SECRET, mode, principal);
    let app = router_with_auth(config, LiveDependencies::default(), auth);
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
    TestApp {
        app,
        store,
        cookie,
        root,
    }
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

async fn get_snapshot(app: Router, cookie: &str, room: &str) -> (StatusCode, Value) {
    let response = app
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/v1/rooms/{room}/snapshot"))
                .header(HOST, "127.0.0.1:7313")
                .header(ORIGIN, "http://127.0.0.1:7313")
                .header(COOKIE, cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("snapshot response");
    let status = response.status();
    let body = to_bytes(response.into_body(), 64 * 1024)
        .await
        .expect("snapshot response body");
    let value = serde_json::from_slice(&body).expect("JSON snapshot response");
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

fn request_without_revision(prompt: &str, key: &str) -> Body {
    Body::from(
        json!({
            "prompt": prompt,
            "idempotency_key": key,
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

fn remove_test_root(test: TestApp) {
    let root = test.root.clone();
    drop(test);
    std::fs::remove_dir_all(root).expect("remove scratch directory");
}

#[tokio::test]
async fn route_returns_contract_shaped_results_replays_and_accepts_a_second_fresh_key() {
    let test = authenticated_app(owner(), Mode::Synthetic).await;
    let body = request(NIGHT_WIRE_STARTER_PROMPT, "route-key:0001", json!(0));
    let (status, first) = submit(test.app.clone(), &test.cookie, "room_night_wire", body).await;
    assert_eq!(status, StatusCode::OK);
    let first_result: SubmissionResult =
        serde_json::from_value(first.clone()).expect("response matches SubmissionResult");
    let example: Value = serde_json::from_str(CONTRACT_EXAMPLE).expect("contract example");
    let response_keys = first
        .as_object()
        .expect("response object")
        .keys()
        .collect::<Vec<_>>();
    let example_keys = example
        .as_object()
        .expect("example object")
        .keys()
        .collect::<Vec<_>>();
    assert_eq!(response_keys, example_keys);
    assert_eq!(first_result.revision, 5);

    let room = RoomId::parse("room_night_wire").unwrap();
    let revision = test.store.room_revision(&room).await.unwrap();
    let event_count = test.store.committed_events(&room, 0).await.unwrap().len();
    let replay_body = request(NIGHT_WIRE_STARTER_PROMPT, "route-key:0001", json!(0));
    let (replay_status, replay) = submit(
        test.app.clone(),
        &test.cookie,
        "room_night_wire",
        replay_body,
    )
    .await;
    assert_eq!(replay_status, StatusCode::OK);
    assert_eq!(replay, first);
    assert_eq!(test.store.room_revision(&room).await.unwrap(), revision);
    assert_eq!(
        test.store.committed_events(&room, 0).await.unwrap().len(),
        event_count
    );

    let (second_status, second) = submit(
        test.app.clone(),
        &test.cookie,
        "room_night_wire",
        request(NIGHT_WIRE_STARTER_PROMPT, "route-key:0002", json!(5)),
    )
    .await;
    assert_eq!(second_status, StatusCode::OK);
    assert_eq!(second["revision"], 10);
    assert_ne!(second["submission_id"], first["submission_id"]);
    assert_ne!(second["artifact_ids"], first["artifact_ids"]);
    remove_test_root(test);
}

#[tokio::test]
async fn omitted_revision_route_requests_commit_concurrently_and_explicit_stale_still_conflicts() {
    const SUBMISSION_COUNT: usize = 32;
    let test = authenticated_app(owner(), Mode::Synthetic).await;
    let mut tasks = Vec::with_capacity(SUBMISSION_COUNT);
    for index in 0..SUBMISSION_COUNT {
        let app = test.app.clone();
        let cookie = test.cookie.clone();
        tasks.push(tokio::spawn(async move {
            submit(
                app,
                &cookie,
                "room_night_wire",
                request_without_revision(
                    NIGHT_WIRE_STARTER_PROMPT,
                    &format!("route-key:concurrent-{index:02}"),
                ),
            )
            .await
        }));
    }

    let mut revisions = BTreeSet::new();
    for task in tasks {
        let (status, result) = task.await.expect("route task completes");
        assert_eq!(status, StatusCode::OK, "unexpected response: {result}");
        revisions.insert(result["revision"].as_u64().expect("result revision"));
    }
    assert_eq!(revisions.len(), SUBMISSION_COUNT);
    assert!(revisions.iter().all(|revision| *revision > 0));
    assert!(
        revisions.iter().all(
            |revision| *revision <= u64::try_from(SUBMISSION_COUNT * 5).expect("test revision")
        )
    );

    let (stale_status, stale_problem) = submit(
        test.app.clone(),
        &test.cookie,
        "room_night_wire",
        request(NIGHT_WIRE_STARTER_PROMPT, "route-key:stale-after", json!(0)),
    )
    .await;
    assert_eq!(stale_status, StatusCode::CONFLICT);
    assert_eq!(stale_problem["code"], "stale_revision");
    let room = RoomId::parse("room_night_wire").expect("room id");
    assert_eq!(
        test.store
            .room_revision(&room)
            .await
            .expect("room revision")
            .get(),
        u64::try_from(SUBMISSION_COUNT * 5).expect("test revision")
    );
    remove_test_root(test);
}

#[tokio::test]
async fn fresh_room_snapshot_route_returns_authoritative_empty_state() {
    let test = authenticated_app(owner(), Mode::Synthetic).await;
    let (status, snapshot) = get_snapshot(test.app.clone(), &test.cookie, "room_night_wire").await;
    assert_eq!(status, StatusCode::OK, "unexpected response: {snapshot}");
    assert_eq!(snapshot["revision"], 0);
    assert_eq!(snapshot["watermark"]["event_seq"], 0);
    assert_eq!(snapshot["participants"].as_array().map(Vec::len), Some(1));
    assert_eq!(snapshot["contributions"].as_array().map(Vec::len), Some(0));
    assert_eq!(snapshot["artifacts"].as_array().map(Vec::len), Some(0));
    assert_eq!(snapshot["evidence"].as_array().map(Vec::len), Some(0));
    assert!(snapshot.get("filing").is_none());
    remove_test_root(test);
}

#[tokio::test]
async fn snapshot_route_exposes_authoritative_persisted_evidence_and_dissent() {
    let test = authenticated_app(owner(), Mode::Synthetic).await;
    let (submit_status, result) = submit(
        test.app.clone(),
        &test.cookie,
        "room_night_wire",
        request(NIGHT_WIRE_STARTER_PROMPT, "route-key:snapshot", json!(0)),
    )
    .await;
    assert_eq!(submit_status, StatusCode::OK);

    let (status, snapshot) = get_snapshot(test.app.clone(), &test.cookie, "room_night_wire").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(snapshot["room"]["room_id"], "room_night_wire");
    assert_eq!(snapshot["revision"], result["revision"]);
    assert_eq!(snapshot["mode"], "synthetic");
    assert_eq!(snapshot["synthetic"], true);
    assert_eq!(snapshot["filing"], result["filing"]);
    assert_eq!(snapshot["evidence"].as_array().map(Vec::len), Some(1));
    assert!(
        snapshot["evidence"][0]["excerpt"]
            .as_str()
            .is_some_and(|excerpt| !excerpt.is_empty())
    );
    let verdict = snapshot["artifacts"]
        .as_array()
        .expect("artifacts")
        .iter()
        .find(|artifact| artifact["kind"] == "verdict")
        .expect("persisted verdict");
    assert_eq!(verdict["dissent"].as_array().map(Vec::len), Some(1));
    assert!(
        verdict["dissent"][0]
            .get("linked_contribution_ids")
            .is_none()
    );
    assert_eq!(snapshot["counts"]["participants"], 3);
    assert_eq!(snapshot["counts"]["human_participants"], 1);
    assert_eq!(snapshot["counts"]["bot_participants"], 2);
    let participants = snapshot["participants"].as_array().expect("participants");
    assert!(participants.iter().any(|participant| {
        participant["principal_id"] == "prn_risk_bot"
            && participant["display_name"] == "Risk Desk"
            && participant["handle"] == "@risk"
    }));
    assert_eq!(snapshot["counts"]["evidence_items"], 1);
    assert_eq!(snapshot["counts"]["dissent_items"], 1);
    remove_test_root(test);
}

#[tokio::test]
async fn route_rejects_unauthorized_principal_and_room_mismatch_without_writes() {
    let outsider_test = authenticated_app(outsider(), Mode::Synthetic).await;
    let (status, problem) = submit(
        outsider_test.app.clone(),
        &outsider_test.cookie,
        "room_night_wire",
        request(NIGHT_WIRE_STARTER_PROMPT, "route-key:0003", json!(0)),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(problem["code"], "forbidden");
    assert_room_unchanged(&outsider_test.store, "room_night_wire").await;
    remove_test_root(outsider_test);

    let owner_test = authenticated_app(owner(), Mode::Synthetic).await;
    let (status, problem) = submit(
        owner_test.app.clone(),
        &owner_test.cookie,
        "room_other",
        request(NIGHT_WIRE_STARTER_PROMPT, "route-key:0004", json!(0)),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(problem["code"], "room_not_found");
    assert_room_unchanged(&owner_test.store, "room_other").await;
    assert_room_unchanged(&owner_test.store, "room_night_wire").await;
    remove_test_root(owner_test);
}

#[tokio::test]
async fn unknown_scripted_room_with_wide_revision_is_still_not_found() {
    let test = authenticated_app(owner(), Mode::Synthetic).await;
    let (status, problem) = submit(
        test.app.clone(),
        &test.cookie,
        "room_other",
        request(
            NIGHT_WIRE_STARTER_PROMPT,
            "route-key:wide-room",
            json!(9_223_372_036_854_775_808_u64),
        ),
    )
    .await;

    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(problem["code"], "room_not_found");
    assert_room_unchanged(&test.store, "room_other").await;
    assert_room_unchanged(&test.store, "room_night_wire").await;
    remove_test_root(test);
}

#[tokio::test]
async fn route_rejects_stale_revision_and_supported_conflicting_key_reuse_without_writes() {
    let stale_test = authenticated_app(owner(), Mode::Synthetic).await;
    let (status, problem) = submit(
        stale_test.app.clone(),
        &stale_test.cookie,
        "room_night_wire",
        request(NIGHT_WIRE_STARTER_PROMPT, "route-key:0005", json!(1)),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(problem["code"], "stale_revision");
    assert_room_unchanged(&stale_test.store, "room_night_wire").await;
    remove_test_root(stale_test);

    let test = authenticated_app(owner(), Mode::Synthetic).await;
    let (first_status, _) = submit(
        test.app.clone(),
        &test.cookie,
        "room_night_wire",
        request(NIGHT_WIRE_STARTER_PROMPT, "route-key:0006", json!(0)),
    )
    .await;
    assert_eq!(first_status, StatusCode::OK);
    let room = RoomId::parse("room_night_wire").unwrap();
    let revision = test.store.room_revision(&room).await.unwrap();
    let event_count = test.store.committed_events(&room, 0).await.unwrap().len();
    let (conflict_status, problem) = submit(
        test.app.clone(),
        &test.cookie,
        "room_night_wire",
        request(
            "  REVIEW THE SYNTHETIC BOOK AGAINST THE MANDATE AND HIGHLIGHT DISSENT.  ",
            "route-key:0006",
            json!(0),
        ),
    )
    .await;
    assert_eq!(conflict_status, StatusCode::CONFLICT);
    assert_eq!(problem["code"], "conflicting_idempotency_key");
    assert_eq!(test.store.room_revision(&room).await.unwrap(), revision);
    assert_eq!(
        test.store.committed_events(&room, 0).await.unwrap().len(),
        event_count
    );
    remove_test_root(test);
}

#[tokio::test]
async fn unsupported_route_result_replays_and_key_reuse_conflicts_before_prompt_branching() {
    let test = authenticated_app(owner(), Mode::Synthetic).await;
    let unsupported = "Should I buy a live security at today's market price?";
    let (first_status, first) = submit(
        test.app.clone(),
        &test.cookie,
        "room_night_wire",
        request(unsupported, "route-key:scope1", json!(0)),
    )
    .await;
    assert_eq!(first_status, StatusCode::OK);
    assert_eq!(first["status"], "unsupported");
    assert_eq!(first["revision"], 1);

    let (replay_status, replay) = submit(
        test.app.clone(),
        &test.cookie,
        "room_night_wire",
        request(unsupported, "route-key:scope1", json!(0)),
    )
    .await;
    assert_eq!(replay_status, StatusCode::OK);
    assert_eq!(replay, first);

    let (conflict_status, problem) = submit(
        test.app.clone(),
        &test.cookie,
        "room_night_wire",
        request(NIGHT_WIRE_STARTER_PROMPT, "route-key:scope1", json!(1)),
    )
    .await;
    assert_eq!(conflict_status, StatusCode::CONFLICT);
    assert_eq!(problem["code"], "conflicting_idempotency_key");
    let room = RoomId::parse("room_night_wire").unwrap();
    assert_eq!(test.store.room_revision(&room).await.unwrap().get(), 1);
    assert_eq!(
        test.store.committed_events(&room, 0).await.unwrap().len(),
        1
    );
    remove_test_root(test);
}

#[tokio::test]
async fn revision_boundaries_and_malformed_json_return_safe_typed_problems() {
    let test = authenticated_app(owner(), Mode::Synthetic).await;
    let invalid_revisions = [
        request(NIGHT_WIRE_STARTER_PROMPT, "route-key:null01", Value::Null),
        request(NIGHT_WIRE_STARTER_PROMPT, "route-key:neg001", json!(-1)),
        request(NIGHT_WIRE_STARTER_PROMPT, "route-key:frac01", json!(1.5)),
        request(NIGHT_WIRE_STARTER_PROMPT, "route-key:string", json!("1")),
    ];
    for body in invalid_revisions {
        let (status, problem) =
            submit(test.app.clone(), &test.cookie, "room_night_wire", body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(problem["code"], "validation_error");
        assert_eq!(problem["errors"][0]["field"], "expected_revision");
        assert_eq!(problem["errors"][0]["code"], "invalid_type");
    }

    let stale_revisions = [
        ("route-key:range1", "9223372036854775808"),
        ("route-key:over01", "18446744073709551616"),
        (
            "route-key:huge01",
            "10000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
        ),
    ];
    for (idempotency_key, expected_revision) in stale_revisions {
        let (status, problem) = submit(
            test.app.clone(),
            &test.cookie,
            "room_night_wire",
            Body::from(format!(
                "{{\"prompt\":{prompt:?},\"idempotency_key\":{idempotency_key:?},\"expected_revision\":{expected_revision}}}",
                prompt = NIGHT_WIRE_STARTER_PROMPT,
            )),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(problem["code"], "stale_revision");
    }

    let (malformed_status, malformed_problem) = submit(
        test.app.clone(),
        &test.cookie,
        "room_night_wire",
        Body::from("{not-json"),
    )
    .await;
    assert_eq!(malformed_status, StatusCode::BAD_REQUEST);
    assert_eq!(malformed_problem["code"], "validation_error");
    assert_eq!(malformed_problem["errors"][0]["field"], "$body");
    assert_eq!(malformed_problem["errors"][0]["code"], "invalid_json");
    assert_room_unchanged(&test.store, "room_night_wire").await;
    remove_test_root(test);
}

#[tokio::test]
async fn mathematically_exact_integer_revision_lexemes_match_the_contract() {
    let test = authenticated_app(owner(), Mode::Synthetic).await;
    let raw = |prompt: &str, key: &str, literal: &str| {
        Body::from(format!(
            "{{\"prompt\":{prompt:?},\"idempotency_key\":{key:?},\"expected_revision\":{literal}}}"
        ))
    };

    let (status, first) = submit(
        test.app.clone(),
        &test.cookie,
        "room_night_wire",
        raw("Give me live investment advice.", "lexeme-key:unsup", "-0"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "unexpected response: {first}");
    assert_eq!(first["revision"], 1);

    let (status, second) = submit(
        test.app.clone(),
        &test.cookie,
        "room_night_wire",
        raw(NIGHT_WIRE_STARTER_PROMPT, "lexeme-key:supp1", "1.0"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "unexpected response: {second}");
    assert_eq!(second["revision"], 6);

    let (status, third) = submit(
        test.app.clone(),
        &test.cookie,
        "room_night_wire",
        raw(
            "Give me live investment advice.",
            "lexeme-key:unsup2",
            "6e0",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "unexpected response: {third}");
    assert_eq!(third["revision"], 7);

    let (stale_status, stale_problem) = submit(
        test.app.clone(),
        &test.cookie,
        "room_night_wire",
        raw(NIGHT_WIRE_STARTER_PROMPT, "lexeme-key:huge", "1e100"),
    )
    .await;
    assert_eq!(stale_status, StatusCode::CONFLICT);
    assert_eq!(stale_problem["code"], "stale_revision");

    for (key, literal) in [
        ("lexeme-key:frac1", "1e-1"),
        ("lexeme-key:frac2", "7.5"),
        ("lexeme-key:neg1", "-1.0"),
    ] {
        let (status, problem) = submit(
            test.app.clone(),
            &test.cookie,
            "room_night_wire",
            raw(NIGHT_WIRE_STARTER_PROMPT, key, literal),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{literal}: {problem}");
        assert_eq!(problem["code"], "validation_error");
        assert_eq!(problem["errors"][0]["field"], "expected_revision");
        assert_eq!(problem["errors"][0]["code"], "invalid_type");
    }
    let room = RoomId::parse("room_night_wire").expect("room id");
    assert_eq!(
        test.store
            .room_revision(&room)
            .await
            .expect("room revision")
            .get(),
        7
    );
    remove_test_root(test);
}

#[tokio::test]
async fn problem_instance_is_bounded_and_never_echoes_unsafe_room_path_input() {
    let test = authenticated_app(owner(), Mode::Synthetic).await;
    for room in [
        "room%25secret".to_string(),
        format!("room_{}", "a".repeat(300)),
    ] {
        let (_, problem) = submit(
            test.app.clone(),
            &test.cookie,
            &room,
            request(NIGHT_WIRE_STARTER_PROMPT, "route-key:0008", json!(0)),
        )
        .await;
        assert_eq!(problem["instance"], "/api/v1/rooms/_/submissions");
        let instance = problem["instance"].as_str().expect("problem instance");
        assert!(instance.len() <= 240);
        assert!(
            instance
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric()
                    || matches!(byte, b'_' | b'.' | b'/' | b'-'))
        );
    }
    assert_room_unchanged(&test.store, "room_night_wire").await;
    remove_test_root(test);
}

#[tokio::test]
async fn contract_invalid_room_identifiers_return_typed_validation_before_lookup() {
    let test = authenticated_app(owner(), Mode::Synthetic).await;
    let invalid_room = "roomother";
    assert!(
        RoomId::parse(invalid_room).is_ok(),
        "regression exercises the domain/contract grammar gap"
    );

    let (submit_status, submit_problem) = submit(
        test.app.clone(),
        &test.cookie,
        invalid_room,
        request(NIGHT_WIRE_STARTER_PROMPT, "route-key:badroom", json!(0)),
    )
    .await;
    assert_eq!(submit_status, StatusCode::BAD_REQUEST);
    assert_eq!(submit_problem["code"], "validation_error");
    assert_eq!(submit_problem["errors"][0]["field"], "room_id");
    assert_eq!(submit_problem["errors"][0]["code"], "invalid_identifier");
    assert_eq!(submit_problem["instance"], "/api/v1/rooms/_/submissions");

    let (snapshot_status, snapshot_problem) =
        get_snapshot(test.app.clone(), &test.cookie, invalid_room).await;
    assert_eq!(snapshot_status, StatusCode::BAD_REQUEST);
    assert_eq!(snapshot_problem["code"], "validation_error");
    assert_eq!(snapshot_problem["errors"][0]["field"], "room_id");
    assert_eq!(snapshot_problem["errors"][0]["code"], "invalid_identifier");
    assert_eq!(snapshot_problem["instance"], "/api/v1/rooms/_/snapshot");
    assert_room_unchanged(&test.store, "room_night_wire").await;
    remove_test_root(test);
}

#[tokio::test]
async fn malformed_percent_encoded_submission_paths_authenticate_before_typed_validation() {
    let test = authenticated_app(owner(), Mode::Synthetic).await;
    let malformed_path = "/api/v1/rooms/%FF/submissions";

    let unauthorized = test
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(malformed_path)
                .header(HOST, "127.0.0.1:7313")
                .header(ORIGIN, "http://127.0.0.1:7313")
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .expect("unauthorized malformed-path response");
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        unauthorized.headers().get(CACHE_CONTROL).unwrap(),
        "no-store"
    );
    assert!(
        unauthorized
            .headers()
            .get(CONTENT_TYPE)
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("application/problem+json")
    );

    let response = test
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(malformed_path)
                .header(HOST, "127.0.0.1:7313")
                .header(ORIGIN, "http://127.0.0.1:7313")
                .header(CONTENT_TYPE, "application/json")
                .header(COOKIE, &test.cookie)
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .expect("authenticated malformed-path response");
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(response.headers().get(CACHE_CONTROL).unwrap(), "no-store");
    assert!(
        response
            .headers()
            .get(CONTENT_TYPE)
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("application/problem+json")
    );
    let problem: Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 16 * 1024)
            .await
            .expect("submission problem body"),
    )
    .expect("typed submission problem");
    assert_eq!(problem["code"], "validation_error");
    assert_eq!(problem["instance"], "/api/v1/rooms/_/submissions");
    assert_eq!(problem["errors"][0]["field"], "room_id");
    assert_eq!(problem["errors"][0]["code"], "invalid_format");
    assert_room_unchanged(&test.store, "room_night_wire").await;
    remove_test_root(test);
}

#[tokio::test]
async fn malformed_percent_encoded_snapshot_paths_authenticate_before_typed_validation() {
    let test = authenticated_app(owner(), Mode::Synthetic).await;
    let malformed_path = "/api/v1/rooms/%FF/snapshot";

    let unauthorized = test
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(malformed_path)
                .header(HOST, "127.0.0.1:7313")
                .header(ORIGIN, "http://127.0.0.1:7313")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("unauthorized malformed snapshot response");
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        unauthorized.headers().get(CACHE_CONTROL).unwrap(),
        "no-store"
    );

    let response = test
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(malformed_path)
                .header(HOST, "127.0.0.1:7313")
                .header(ORIGIN, "http://127.0.0.1:7313")
                .header(COOKIE, &test.cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("authenticated malformed snapshot response");
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(response.headers().get(CACHE_CONTROL).unwrap(), "no-store");
    assert!(
        response
            .headers()
            .get(CONTENT_TYPE)
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("application/problem+json")
    );
    let problem: Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 16 * 1024)
            .await
            .expect("snapshot problem body"),
    )
    .expect("typed snapshot problem");
    assert_eq!(problem["code"], "validation_error");
    assert_eq!(problem["instance"], "/api/v1/rooms/_/snapshot");
    assert_eq!(problem["errors"][0]["field"], "room_id");
    assert_eq!(problem["errors"][0]["code"], "invalid_format");
    assert_room_unchanged(&test.store, "room_night_wire").await;
    remove_test_root(test);
}

#[tokio::test]
async fn live_mode_router_has_no_synthetic_store_capability_and_does_not_write() {
    let test = authenticated_app(owner(), Mode::Live).await;
    let (status, problem) = submit(
        test.app.clone(),
        &test.cookie,
        "room_night_wire",
        request(NIGHT_WIRE_STARTER_PROMPT, "route-key:live01", json!(0)),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(problem["code"], "store_unavailable");
    assert_room_unchanged(&test.store, "room_night_wire").await;
    remove_test_root(test);
}
