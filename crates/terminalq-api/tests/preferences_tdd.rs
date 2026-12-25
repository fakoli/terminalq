use axum::body::{Body, to_bytes};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, COOKIE, HOST, ORIGIN, SET_COOKIE};
use axum::http::{Method, Request, StatusCode};
use axum::response::Response;
use serde_json::{Value, json};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use terminalq_api::auth::AuthState;
use terminalq_api::config::{AppConfig, Mode};
use terminalq_api::health::LiveDependencies;
use terminalq_api::server::{bind, router_with_auth_and_preferences, serve_on_with_auth};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::room::RoomId;
use terminalq_store::preferences::{PreferenceError, PreferenceStore};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tower::ServiceExt;

static NEXT_DATABASE: AtomicU64 = AtomicU64::new(1);
const OWNER_ID: &str = "prn_owner_human";
const RETURN_ROOM_ID: &str = "room_night_wire";
const PRIVATE_MARKER: &str = "PRIVATE-REVOKED-BRIEFING-CONTENT";
const PRIVATE_ROOM_TITLE: &str = "Private Returning Reader Room";

struct TestDatabase {
    root: std::path::PathBuf,
    store: PreferenceStore,
    cleanup_on_drop: bool,
}

impl TestDatabase {
    async fn new(label: &str) -> Self {
        let sequence = NEXT_DATABASE.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "terminalq-preferences-{label}-{}-{sequence}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).expect("create preference test root");
        let store = PreferenceStore::open(root.join("store.sqlite3"))
            .await
            .expect("open migrated preference store");
        Self {
            root,
            store,
            cleanup_on_drop: true,
        }
    }

    async fn new_single_connection(label: &str) -> Self {
        let sequence = NEXT_DATABASE.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "terminalq-preferences-{label}-{}-{sequence}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).expect("create serialized preference test root");
        let options = SqliteConnectOptions::new()
            .filename(root.join("store.sqlite3"))
            .create_if_missing(true)
            .foreign_keys(true)
            .busy_timeout(Duration::from_secs(5));
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .expect("open one-connection preference pool");
        let store = PreferenceStore::new(pool);
        store
            .initialize()
            .await
            .expect("migrate one-connection preference store");
        Self {
            root,
            store,
            cleanup_on_drop: true,
        }
    }

    async fn seed_principal(&self, id: &str, name: &str) {
        sqlx::query(
            "INSERT INTO principals (id, kind, display_name, created_at) VALUES (?, 'human', ?, '2026-01-01T00:00:00Z')",
        )
        .bind(id)
        .bind(name)
        .execute(self.store.pool())
        .await
        .expect("seed principal");
    }

    async fn seed_room(&self, id: &str, owner: &str, title: &str) {
        sqlx::query(
            "INSERT INTO rooms (id, owner_principal_id, title, created_at) VALUES (?, ?, ?, '2026-01-01T00:00:00Z')",
        )
        .bind(id)
        .bind(owner)
        .bind(title)
        .execute(self.store.pool())
        .await
        .expect("seed room");
    }

    async fn add_member(&self, room_id: &str, principal_id: &str) {
        sqlx::query(
            "INSERT INTO room_members (room_id, principal_id, role) VALUES (?, ?, 'member')",
        )
        .bind(room_id)
        .bind(principal_id)
        .execute(self.store.pool())
        .await
        .expect("seed room member");
    }

    async fn save_snapshot(&self, room_id: &str, snapshot: &Value) {
        sqlx::query(
            "INSERT INTO room_snapshots (room_id, revision, snapshot_json, updated_at) VALUES (?, 7, ?, '2026-01-15T14:30:00Z')",
        )
        .bind(room_id)
        .bind(snapshot.to_string())
        .execute(self.store.pool())
        .await
        .expect("seed room snapshot");
    }

    async fn close(mut self) -> std::path::PathBuf {
        self.store.close().await;
        self.cleanup_on_drop = false;
        self.root.clone()
    }
}

impl Drop for TestDatabase {
    fn drop(&mut self) {
        if self.cleanup_on_drop {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }
}

fn app(root: &std::path::Path, secret: &str, store: PreferenceStore) -> axum::Router {
    router_with_auth_and_preferences(
        AppConfig::new(root, Mode::Synthetic),
        LiveDependencies::default(),
        AuthState::from_bootstrap_secret(secret, Mode::Synthetic),
        store,
    )
}

async fn send(
    app: &axum::Router,
    method: Method,
    path: &str,
    cookie: Option<&str>,
    body: Option<Value>,
) -> Response {
    let mut builder = Request::builder()
        .method(method.clone())
        .uri(path)
        .header(HOST, "127.0.0.1:7313");
    if method != Method::GET {
        builder = builder.header(ORIGIN, "http://127.0.0.1:7313");
    }
    if let Some(cookie) = cookie {
        builder = builder.header(COOKIE, cookie);
    }
    let body = match body {
        Some(body) => {
            builder = builder.header(CONTENT_TYPE, "application/json");
            Body::from(body.to_string())
        }
        None => Body::empty(),
    };
    app.clone()
        .oneshot(builder.body(body).expect("HTTP request"))
        .await
        .expect("router response")
}

async fn body_json(response: Response) -> Value {
    let bytes = to_bytes(response.into_body(), 64 * 1024)
        .await
        .expect("bounded JSON body");
    serde_json::from_slice(&bytes).expect("JSON response")
}

struct RealServer {
    address: std::net::SocketAddr,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for RealServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn start_real_server(root: &std::path::Path, secret: &str) -> RealServer {
    let config = AppConfig::new(root, Mode::Synthetic);
    std::fs::create_dir_all(config.active_root()).expect("create clean active root");
    let (listener, address) = bind(0).await.expect("bind production server path");
    let auth = AuthState::from_bootstrap_secret(secret, Mode::Synthetic);
    let live = LiveDependencies::default();
    let preferences = PreferenceStore::open(config.store_path())
        .await
        .expect("open production preference store");
    let task = tokio::spawn(async move {
        serve_on_with_auth(listener, config, live, auth, preferences)
            .await
            .expect("serve production preference path");
    });
    RealServer { address, task }
}

async fn raw_request(address: std::net::SocketAddr, request: String) -> String {
    let mut stream = TcpStream::connect(address)
        .await
        .expect("connect production server");
    stream
        .write_all(request.as_bytes())
        .await
        .expect("write production request");
    let mut response = Vec::new();
    stream
        .read_to_end(&mut response)
        .await
        .expect("read production response");
    String::from_utf8(response).expect("HTTP response is UTF-8")
}

fn raw_body(response: &str) -> &str {
    response.split_once("\r\n\r\n").map_or("", |(_, body)| body)
}

fn raw_header<'a>(response: &'a str, name: &str) -> Option<&'a str> {
    response
        .split("\r\n")
        .skip(1)
        .take_while(|line| !line.is_empty())
        .find_map(|line| {
            let (header_name, value) = line.split_once(':')?;
            header_name
                .eq_ignore_ascii_case(name)
                .then_some(value.trim())
        })
}

async fn establish_real_session(server: &RealServer, secret: &str) -> String {
    let body = json!({"secret": secret}).to_string();
    let response = raw_request(
        server.address,
        format!(
            "POST /api/v1/session/bootstrap HTTP/1.1\r\nHost: {address}\r\nOrigin: http://{address}\r\nContent-Type: application/json\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}",
            address = server.address,
            length = body.len(),
        ),
    )
    .await;
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    raw_header(&response, "set-cookie")
        .and_then(|value| value.split(';').next())
        .expect("production session cookie")
        .to_owned()
}

fn assert_frozen_unavailable_problem(body: &Value, instance: &str) {
    assert_eq!(
        body,
        &json!({
            "type": "https://terminalq.local/problems/unavailable",
            "title": "Service unavailable",
            "status": 503,
            "detail": "The store is temporarily unavailable.",
            "code": "store_unavailable",
            "instance": instance
        }),
        "emitted 503 must match the frozen UnavailableProblem schema"
    );
}

async fn establish_session(app: &axum::Router, secret: &str) -> String {
    let response = send(
        app,
        Method::POST,
        "/api/v1/session/bootstrap",
        None,
        Some(json!({"secret": secret})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    response
        .headers()
        .get(SET_COOKIE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .expect("session cookie")
        .to_owned()
}

fn saved_snapshot() -> Value {
    let mut snapshot: Value = serde_json::from_str(include_str!(
        "../../../contracts/examples/room-snapshot.json"
    ))
    .expect("valid golden room snapshot");
    snapshot["room"]["title"] = Value::String(PRIVATE_ROOM_TITLE.to_owned());
    snapshot["artifacts"][0]["lede"] = Value::String(PRIVATE_MARKER.to_owned());
    snapshot
}

async fn seed_returning_reader(database: &TestDatabase) {
    database.seed_principal(OWNER_ID, "Local Owner").await;
    database
        .seed_principal("prn_room_owner", "Room Owner")
        .await;
    database
        .seed_room(RETURN_ROOM_ID, "prn_room_owner", PRIVATE_ROOM_TITLE)
        .await;
    database.add_member(RETURN_ROOM_ID, OWNER_ID).await;
    database
        .save_snapshot(RETURN_ROOM_ID, &saved_snapshot())
        .await;
}

#[tokio::test]
async fn clean_production_start_provisions_owner_before_default_preferences_are_served() {
    let sequence = NEXT_DATABASE.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "terminalq-preferences-real-start-{}-{sequence}",
        std::process::id()
    ));
    let secret = "clean-production-start";
    let server = start_real_server(&root, secret).await;
    let cookie = establish_real_session(&server, secret).await;
    let response = raw_request(
        server.address,
        format!(
            "GET /api/v1/preferences HTTP/1.1\r\nHost: {address}\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n",
            address = server.address,
        ),
    )
    .await;

    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    let body: Value = serde_json::from_str(raw_body(&response)).expect("default preference JSON");
    assert_eq!(body["principal_id"], OWNER_ID);
    assert_eq!(body["last_selected_room_id"], Value::Null);
    assert_eq!(body["last_selected_status"], "none");
    assert_eq!(body["unavailable_notice"], Value::Null);
    assert_eq!(body["revision"], 0);
    assert_eq!(body["updated_at"], "1970-01-01T00:00:00Z");

    let config = AppConfig::new(&root, Mode::Synthetic);
    let verification = PreferenceStore::open(config.store_path())
        .await
        .expect("reopen production store");
    let owner: (String, String) =
        sqlx::query_as("SELECT kind, display_name FROM principals WHERE id = ?")
            .bind(OWNER_ID)
            .fetch_one(verification.pool())
            .await
            .expect("durably provisioned owner");
    assert_eq!(owner, ("human".to_owned(), "Local Owner".to_owned()));
    verification.close().await;
    drop(server);
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn production_start_reconciles_existing_human_owner_without_replacing_identity() {
    let sequence = NEXT_DATABASE.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "terminalq-preferences-owner-reconcile-{}-{sequence}",
        std::process::id()
    ));
    let config = AppConfig::new(&root, Mode::Synthetic);
    std::fs::create_dir_all(config.active_root()).expect("create reconcile active root");
    let seed = PreferenceStore::open(config.store_path())
        .await
        .expect("open reconcile store");
    sqlx::query(
        "INSERT INTO principals (id, kind, display_name, created_at) VALUES (?, 'human', 'Stale Owner Name', '2025-01-01T00:00:00Z')",
    )
    .bind(OWNER_ID)
    .execute(seed.pool())
    .await
    .expect("seed stale owner metadata");
    seed.close().await;

    let secret = "reconcile-production-start";
    let server = start_real_server(&root, secret).await;
    let cookie = establish_real_session(&server, secret).await;
    let response = raw_request(
        server.address,
        format!(
            "GET /api/v1/preferences HTTP/1.1\r\nHost: {address}\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n",
            address = server.address,
        ),
    )
    .await;
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");

    let verification = PreferenceStore::open(config.store_path())
        .await
        .expect("reopen reconciled store");
    let owner: (String, String, String) =
        sqlx::query_as("SELECT id, display_name, created_at FROM principals WHERE id = ?")
            .bind(OWNER_ID)
            .fetch_one(verification.pool())
            .await
            .expect("reconciled owner");
    assert_eq!(owner.0, OWNER_ID);
    assert_eq!(owner.1, "Local Owner");
    assert_eq!(owner.2, "2025-01-01T00:00:00Z");
    verification.close().await;
    drop(server);
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn contract_invalid_room_identifiers_are_validation_errors_at_both_http_boundaries() {
    let database = TestDatabase::new("identifier-boundary").await;
    database.seed_principal(OWNER_ID, "Local Owner").await;
    let app = app(
        &database.root,
        "identifier-bootstrap",
        database.store.clone(),
    );
    let cookie = establish_session(&app, "identifier-bootstrap").await;

    for invalid in ["a", "r1"] {
        assert!(
            RoomId::parse(invalid).is_ok(),
            "regression must exercise the domain/contract grammar gap"
        );
        let update = send(
            &app,
            Method::PUT,
            "/api/v1/preferences",
            Some(&cookie),
            Some(json!({"last_selected_room_id": invalid})),
        )
        .await;
        assert_eq!(
            update.status(),
            StatusCode::BAD_REQUEST,
            "PUT accepted {invalid}"
        );
        let update = body_json(update).await;
        assert_eq!(update["code"], "validation_error");
        assert_eq!(update["errors"][0]["field"], "last_selected_room_id");
        assert_eq!(update["errors"][0]["code"], "invalid_identifier");

        let snapshot = send(
            &app,
            Method::GET,
            &format!("/api/v1/rooms/{invalid}/snapshot"),
            Some(&cookie),
            None,
        )
        .await;
        assert_eq!(
            snapshot.status(),
            StatusCode::BAD_REQUEST,
            "snapshot path accepted {invalid}"
        );
        let snapshot = body_json(snapshot).await;
        assert_eq!(snapshot["code"], "validation_error");
        assert_eq!(snapshot["errors"][0]["field"], "room_id");
        assert_eq!(snapshot["errors"][0]["code"], "invalid_identifier");
    }

    drop(app);
    database.store.close().await;
}

#[tokio::test]
async fn malformed_percent_encoded_snapshot_path_authenticates_before_contract_problem() {
    let database = TestDatabase::new("malformed-path").await;
    database.seed_principal(OWNER_ID, "Local Owner").await;
    let app = app(
        &database.root,
        "malformed-path-bootstrap",
        database.store.clone(),
    );

    let unauthorized = send(&app, Method::GET, "/api/v1/rooms/%FF/snapshot", None, None).await;
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        unauthorized.headers()[CONTENT_TYPE],
        "application/problem+json"
    );
    let unauthorized = body_json(unauthorized).await;
    assert_eq!(unauthorized["code"], "unauthorized");
    assert_eq!(unauthorized["instance"], "/unknown");

    let cookie = establish_session(&app, "malformed-path-bootstrap").await;
    let malformed = send(
        &app,
        Method::GET,
        "/api/v1/rooms/%FF/snapshot",
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(malformed.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        malformed.headers()[CONTENT_TYPE],
        "application/problem+json"
    );
    let malformed = body_json(malformed).await;
    assert_eq!(malformed["code"], "validation_error");
    assert_eq!(malformed["errors"][0]["field"], "room_id");
    assert_eq!(malformed["errors"][0]["code"], "invalid_identifier");
    assert_eq!(malformed["instance"], "/unknown");

    drop(app);
    database.store.close().await;
}

#[tokio::test]
async fn preferences_update_requires_exact_application_json_content_type() {
    let database = TestDatabase::new("content-type").await;
    database.seed_principal(OWNER_ID, "Local Owner").await;
    let app = app(
        &database.root,
        "content-type-bootstrap",
        database.store.clone(),
    );
    let cookie = establish_session(&app, "content-type-bootstrap").await;
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PUT)
                .uri("/api/v1/preferences")
                .header(HOST, "127.0.0.1:7313")
                .header(ORIGIN, "http://127.0.0.1:7313")
                .header(COOKIE, cookie)
                .header(CONTENT_TYPE, "application/problem+json")
                .body(Body::from(
                    json!({"last_selected_room_id": null}).to_string(),
                ))
                .expect("preference content-type request"),
        )
        .await
        .expect("preference content-type response");

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let response = body_json(response).await;
    assert_eq!(response["code"], "validation_error");
    assert_eq!(response["errors"][0]["field"], "$body");
    assert_eq!(response["errors"][0]["code"], "invalid_json");

    database.store.close().await;
}

#[tokio::test]
async fn preferences_update_rejects_explicit_null_expected_revision() {
    let database = TestDatabase::new("null-expected-revision").await;
    database.seed_principal(OWNER_ID, "Local Owner").await;
    let app = app(
        &database.root,
        "null-expected-revision-bootstrap",
        database.store.clone(),
    );
    let cookie = establish_session(&app, "null-expected-revision-bootstrap").await;

    let response = send(
        &app,
        Method::PUT,
        "/api/v1/preferences",
        Some(&cookie),
        Some(json!({
            "last_selected_room_id": null,
            "expected_revision": null
        })),
    )
    .await;

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(response.headers()[CONTENT_TYPE], "application/problem+json");
    let response = body_json(response).await;
    assert_eq!(
        response["type"],
        "https://terminalq.local/problems/validation-error"
    );
    assert_eq!(response["code"], "validation_error");
    assert_eq!(response["errors"][0]["field"], "expected_revision");
    assert_eq!(response["errors"][0]["code"], "invalid_type");

    let current = database
        .store
        .read(&PrincipalId::parse(OWNER_ID).expect("owner id"))
        .await
        .expect("read unchanged preference");
    assert_eq!(current.revision(), 0);
    assert!(current.last_selected_room_id().is_none());

    drop(app);
    database.store.close().await;
}

#[tokio::test]
async fn authorized_snapshot_rejects_payload_bound_to_a_different_room() {
    let database = TestDatabase::new("snapshot-binding").await;
    seed_returning_reader(&database).await;
    let mut mismatched = saved_snapshot();
    mismatched["room"]["room_id"] = Value::String("room_private".to_owned());
    mismatched["artifacts"][0]["room_id"] = Value::String("room_private".to_owned());
    mismatched["artifacts"][0]["lede"] = Value::String("PRIVATE-CROSS-ROOM-PAYLOAD".to_owned());
    sqlx::query("UPDATE room_snapshots SET snapshot_json = ? WHERE room_id = ?")
        .bind(mismatched.to_string())
        .bind(RETURN_ROOM_ID)
        .execute(database.store.pool())
        .await
        .expect("persist adversarial mismatched snapshot row");

    let app = app(
        &database.root,
        "snapshot-binding-bootstrap",
        database.store.clone(),
    );
    let cookie = establish_session(&app, "snapshot-binding-bootstrap").await;
    let response = send(
        &app,
        Method::GET,
        &format!("/api/v1/rooms/{RETURN_ROOM_ID}/snapshot"),
        Some(&cookie),
        None,
    )
    .await;

    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(response.headers()[CONTENT_TYPE], "application/problem+json");
    assert_eq!(response.headers()[CACHE_CONTROL], "no-store");
    let body = body_json(response).await;
    assert_frozen_unavailable_problem(&body, "/unknown");
    assert!(!body.to_string().contains("PRIVATE-CROSS-ROOM-PAYLOAD"));

    drop(app);
    database.store.close().await;
}

#[tokio::test]
async fn authorized_user_reopens_persisted_room_and_saved_snapshot_after_restart() {
    let database = TestDatabase::new("restart").await;
    seed_returning_reader(&database).await;
    let first_app = app(&database.root, "first-bootstrap", database.store.clone());
    let first_cookie = establish_session(&first_app, "first-bootstrap").await;

    let updated = send(
        &first_app,
        Method::PUT,
        "/api/v1/preferences",
        Some(&first_cookie),
        Some(json!({
            "last_selected_room_id": RETURN_ROOM_ID,
            "expected_revision": 0
        })),
    )
    .await;
    assert_eq!(updated.status(), StatusCode::OK);
    assert_eq!(updated.headers()[CACHE_CONTROL], "no-store");
    let updated = body_json(updated).await;
    assert_eq!(updated["principal_id"], OWNER_ID);
    assert_eq!(updated["last_selected_room_id"], RETURN_ROOM_ID);
    assert_eq!(updated["last_selected_status"], "available");
    assert_eq!(updated["revision"], 1);

    drop(first_app);
    let root = database.close().await;
    let reopened_store = PreferenceStore::open(root.join("store.sqlite3"))
        .await
        .expect("reopen existing store");
    let reopened_app = app(&root, "second-bootstrap", reopened_store.clone());
    let reopened_cookie = establish_session(&reopened_app, "second-bootstrap").await;

    let preferences = send(
        &reopened_app,
        Method::GET,
        "/api/v1/preferences",
        Some(&reopened_cookie),
        None,
    )
    .await;
    assert_eq!(preferences.status(), StatusCode::OK);
    let preferences = body_json(preferences).await;
    assert_eq!(preferences["last_selected_room_id"], RETURN_ROOM_ID);
    assert_eq!(preferences["last_selected_status"], "available");
    assert_eq!(preferences["revision"], 1);

    let snapshot = send(
        &reopened_app,
        Method::GET,
        &format!("/api/v1/rooms/{RETURN_ROOM_ID}/snapshot"),
        Some(&reopened_cookie),
        None,
    )
    .await;
    assert_eq!(snapshot.status(), StatusCode::OK);
    assert_eq!(snapshot.headers()[CACHE_CONTROL], "no-store");
    let snapshot = body_json(snapshot).await;
    assert_eq!(snapshot["room"]["room_id"], RETURN_ROOM_ID);
    assert_eq!(snapshot["artifacts"][0]["artifact_id"], "brief_0001");
    assert_eq!(snapshot["artifacts"][0]["lede"], PRIVATE_MARKER);
    assert_eq!(
        snapshot["artifacts"][0]["evidence_ids"][0],
        "evd_filing_001"
    );
    assert_eq!(snapshot["evidence"][0]["evidence_id"], "evd_filing_001");

    drop(reopened_app);
    reopened_store.close().await;
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn revoked_saved_room_returns_safe_unavailable_without_snapshot_content() {
    let database = TestDatabase::new("revoked").await;
    seed_returning_reader(&database).await;
    let first_app = app(&database.root, "select-bootstrap", database.store.clone());
    let cookie = establish_session(&first_app, "select-bootstrap").await;
    let selected = send(
        &first_app,
        Method::PUT,
        "/api/v1/preferences",
        Some(&cookie),
        Some(json!({"last_selected_room_id": RETURN_ROOM_ID})),
    )
    .await;
    assert_eq!(selected.status(), StatusCode::OK);

    sqlx::query("DELETE FROM room_members WHERE room_id = ? AND principal_id = ?")
        .bind(RETURN_ROOM_ID)
        .bind(OWNER_ID)
        .execute(database.store.pool())
        .await
        .expect("revoke non-owner room membership");
    drop(first_app);
    let root = database.close().await;

    let reopened_store = PreferenceStore::open(root.join("store.sqlite3"))
        .await
        .expect("reopen revoked store");
    let reopened_app = app(&root, "revoked-bootstrap", reopened_store.clone());
    let cookie = establish_session(&reopened_app, "revoked-bootstrap").await;
    let preferences = send(
        &reopened_app,
        Method::GET,
        "/api/v1/preferences",
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(preferences.status(), StatusCode::OK);
    let preferences_text = to_bytes(preferences.into_body(), 16 * 1024)
        .await
        .expect("preference body");
    let preferences_text = String::from_utf8(preferences_text.to_vec()).expect("UTF-8 JSON");
    assert!(preferences_text.contains("\"last_selected_status\":\"unavailable\""));
    assert!(preferences_text.contains("The previously selected room is unavailable."));
    assert!(!preferences_text.contains(PRIVATE_MARKER));
    assert!(!preferences_text.contains(PRIVATE_ROOM_TITLE));

    let snapshot = send(
        &reopened_app,
        Method::GET,
        &format!("/api/v1/rooms/{RETURN_ROOM_ID}/snapshot"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(snapshot.status(), StatusCode::NOT_FOUND);
    let snapshot_text = to_bytes(snapshot.into_body(), 16 * 1024)
        .await
        .expect("not-found body");
    let snapshot_text = String::from_utf8(snapshot_text.to_vec()).expect("UTF-8 problem");
    assert!(snapshot_text.contains("\"code\":\"room_not_found\""));
    assert!(!snapshot_text.contains(PRIVATE_MARKER));
    assert!(!snapshot_text.contains(PRIVATE_ROOM_TITLE));

    drop(reopened_app);
    reopened_store.close().await;
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn unauthorized_and_nonexistent_room_updates_fail_closed_and_preserve_preferences() {
    let database = TestDatabase::new("denials").await;
    seed_returning_reader(&database).await;
    database
        .seed_room("room_private_other", "prn_room_owner", "Secret Other Room")
        .await;
    let app = app(&database.root, "denial-bootstrap", database.store.clone());
    let cookie = establish_session(&app, "denial-bootstrap").await;

    let selected = send(
        &app,
        Method::PUT,
        "/api/v1/preferences",
        Some(&cookie),
        Some(json!({"last_selected_room_id": RETURN_ROOM_ID})),
    )
    .await;
    assert_eq!(selected.status(), StatusCode::OK);

    let forbidden = send(
        &app,
        Method::PUT,
        "/api/v1/preferences",
        Some(&cookie),
        Some(json!({"last_selected_room_id": "room_private_other"})),
    )
    .await;
    assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);
    let forbidden = body_json(forbidden).await;
    assert_eq!(forbidden["code"], "forbidden");
    assert!(!forbidden.to_string().contains("Secret Other Room"));

    let missing = send(
        &app,
        Method::PUT,
        "/api/v1/preferences",
        Some(&cookie),
        Some(json!({"last_selected_room_id": "room_missing_private"})),
    )
    .await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    let missing = body_json(missing).await;
    assert_eq!(missing["code"], "room_not_found");

    let missing_required_field = send(
        &app,
        Method::PUT,
        "/api/v1/preferences",
        Some(&cookie),
        Some(json!({"expected_revision": 1})),
    )
    .await;
    assert_eq!(missing_required_field.status(), StatusCode::BAD_REQUEST);
    let missing_required_field = body_json(missing_required_field).await;
    assert_eq!(missing_required_field["code"], "validation_error");

    let current = send(
        &app,
        Method::GET,
        "/api/v1/preferences",
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(current.status(), StatusCode::OK);
    let current = body_json(current).await;
    assert_eq!(current["last_selected_room_id"], RETURN_ROOM_ID);
    assert_eq!(current["revision"], 1);

    let stale = send(
        &app,
        Method::PUT,
        "/api/v1/preferences",
        Some(&cookie),
        Some(json!({
            "last_selected_room_id": null,
            "expected_revision": 0
        })),
    )
    .await;
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    let stale = body_json(stale).await;
    assert_eq!(stale["code"], "stale_revision");

    drop(app);
    database.store.close().await;
}

#[tokio::test]
async fn concurrent_cas_updates_each_return_the_row_committed_by_that_writer() {
    let database = TestDatabase::new_single_connection("concurrent-responses").await;
    database.seed_principal(OWNER_ID, "Local Owner").await;
    database
        .seed_room("room_first", OWNER_ID, "First Room")
        .await;
    database
        .seed_room("room_second", OWNER_ID, "Second Room")
        .await;

    let held_connection = database
        .store
        .pool()
        .acquire()
        .await
        .expect("hold the only SQLite connection");
    let first_store = database.store.clone();
    let first = tokio::spawn(async move {
        first_store
            .update(
                &PrincipalId::parse(OWNER_ID).expect("owner id"),
                Some(&RoomId::parse("room_first").expect("first room id")),
                Some(0),
                "2026-01-15T14:30:00Z",
            )
            .await
            .expect("first CAS update")
    });
    tokio::time::sleep(Duration::from_millis(10)).await;

    let second_store = database.store.clone();
    let second = tokio::spawn(async move {
        second_store
            .update(
                &PrincipalId::parse(OWNER_ID).expect("owner id"),
                Some(&RoomId::parse("room_second").expect("second room id")),
                Some(1),
                "2026-01-15T14:31:00Z",
            )
            .await
            .expect("second CAS update")
    });
    tokio::time::sleep(Duration::from_millis(10)).await;
    drop(held_connection);

    let first = first.await.expect("first writer task");
    let second = second.await.expect("second writer task");
    assert_eq!(first.revision(), 1);
    assert_eq!(
        first.last_selected_room_id().map(RoomId::as_str),
        Some("room_first")
    );
    assert_eq!(first.updated_at(), "2026-01-15T14:30:00Z");
    assert_eq!(second.revision(), 2);
    assert_eq!(
        second.last_selected_room_id().map(RoomId::as_str),
        Some("room_second")
    );
    assert_eq!(second.updated_at(), "2026-01-15T14:31:00Z");

    database.store.close().await;
}

#[tokio::test]
async fn preference_store_rejects_non_contract_room_identifiers_on_write_and_read() {
    let database = TestDatabase::new("store-identifiers").await;
    database.seed_principal(OWNER_ID, "Local Owner").await;
    database.seed_room("r1", OWNER_ID, "Short Room").await;
    database
        .seed_room("a", OWNER_ID, "Single Letter Room")
        .await;
    let principal = PrincipalId::parse(OWNER_ID).expect("owner id");

    for invalid in ["r1", "a"] {
        let room_id = RoomId::parse(invalid).expect("domain-valid room id");
        let result = database
            .store
            .update(&principal, Some(&room_id), None, "2026-01-15T14:32:00Z")
            .await;
        assert!(
            matches!(result, Err(PreferenceError::InvalidRoomIdentifier)),
            "preference store accepted non-contract room id {invalid}"
        );
    }

    sqlx::query(
        "INSERT INTO user_preferences \
         (principal_id, last_selected_room_id, revision, updated_at) \
         VALUES (?, 'r1', 1, '2026-01-15T14:33:00Z')",
    )
    .bind(OWNER_ID)
    .execute(database.store.pool())
    .await
    .expect("persist legacy non-contract room preference");
    let result = database.store.read(&principal).await;
    assert!(
        matches!(result, Err(PreferenceError::CorruptData(_))),
        "preference read exposed a non-contract room id"
    );

    let app = app(
        &database.root,
        "store-identifiers-bootstrap",
        database.store.clone(),
    );
    let cookie = establish_session(&app, "store-identifiers-bootstrap").await;
    let response = send(
        &app,
        Method::GET,
        "/api/v1/preferences",
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body = body_json(response).await;
    assert_frozen_unavailable_problem(&body, "/api/v1/preferences");
    assert!(!body.to_string().contains("r1"));

    drop(app);
    database.store.close().await;
}

#[tokio::test]
async fn preferences_are_scoped_to_each_principal_not_process_global_state() {
    let database = TestDatabase::new("per-user").await;
    database.seed_principal(OWNER_ID, "Local Owner").await;
    database
        .seed_principal("prn_second_user", "Second User")
        .await;
    database
        .seed_room("room_owner", OWNER_ID, "Owner Room")
        .await;
    database
        .seed_room("room_second", "prn_second_user", "Second Room")
        .await;

    let owner = PrincipalId::parse(OWNER_ID).expect("owner id");
    let second = PrincipalId::parse("prn_second_user").expect("second id");
    let owner_room = RoomId::parse("room_owner").expect("owner room");
    let second_room = RoomId::parse("room_second").expect("second room");
    database
        .store
        .update(&owner, Some(&owner_room), Some(0), "2026-01-15T14:30:00Z")
        .await
        .expect("save owner preference");
    database
        .store
        .update(&second, Some(&second_room), Some(0), "2026-01-15T14:31:00Z")
        .await
        .expect("save second preference");

    let owner_preference = database.store.read(&owner).await.expect("owner preference");
    let second_preference = database
        .store
        .read(&second)
        .await
        .expect("second preference");
    assert_eq!(
        owner_preference.last_selected_room_id().map(RoomId::as_str),
        Some("room_owner")
    );
    assert_eq!(
        second_preference
            .last_selected_room_id()
            .map(RoomId::as_str),
        Some("room_second")
    );
    assert_ne!(
        owner_preference.principal_id(),
        second_preference.principal_id()
    );

    database.store.close().await;
}
