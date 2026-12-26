//! REST contract, RFC 9457 problem, header, state-transition and domain-invariant
//! verification suite anchored to `contracts/openapi.yaml`.

#![forbid(unsafe_code)]

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, COOKIE, HOST, ORIGIN, SET_COOKIE};
use axum::http::{HeaderMap, Method, Request, StatusCode};
use chrono::DateTime;
use serde_json::{Value, json};
use sqlx::SqlitePool;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use terminalq_api::auth::{
    AuthState, LOCAL_OWNER_DISPLAY_NAME, LOCAL_OWNER_PRINCIPAL_ID, SessionPrincipal,
};
use terminalq_api::config::{AppConfig, Mode, env_home};
use terminalq_api::health::{APPLICATION_VERSION, HealthReport, HealthStatus, LiveDependencies};
use terminalq_api::server::{
    ServerServices, initialize_services_with_ownership_and_preferences, router_with_auth,
    router_with_auth_and_services,
};
use terminalq_domain::DOMAIN_MODEL_VERSION;
use terminalq_domain::authorization::{
    AccessAction, AuthorizationError, authorize_resource_in_room, authorize_room, read_snapshot,
};
use terminalq_domain::identity::{Principal, PrincipalError, PrincipalId, PrincipalKind};
use terminalq_domain::ids::{EventId, IdempotencyKey, Revision};
use terminalq_domain::room::{Resource, ResourceId, ResourceScope, Room, RoomError, RoomId};
use terminalq_runtime::submission::{NIGHT_WIRE_STARTER_PROMPT, ProgressSchedule};
use terminalq_store::STORE_SCHEMA_VERSION;
use terminalq_store::migrations;
use terminalq_store::preferences::{LastSelectedStatus, PreferenceStore};
use terminalq_store::startup::{
    SEED_CREATED_AT, SEED_ROOM_ID, acquire_local_ownership, open_local,
};
use tower::ServiceExt;

const OPENAPI_YAML: &str = include_str!("../../../contracts/openapi.yaml");
const HEALTH_EXAMPLE_JSON: &str = include_str!("../../../contracts/examples/health.json");
const SYNTHETIC_HOST: &str = "127.0.0.1:7313";
const SYNTHETIC_ORIGIN: &str = "http://127.0.0.1:7313";
const BOOTSTRAP_SECRET: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const SECONDARY_ROOM_ID: &str = "room_contract_secondary";
const PRIVATE_SECRET_ROOM_TITLE: &str = "Top-Secret Portfolio Alpha 9942";
const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;

const OWNER_SESSION: SessionPrincipal = SessionPrincipal {
    principal_id: LOCAL_OWNER_PRINCIPAL_ID,
    kind: "human",
    display_name: LOCAL_OWNER_DISPLAY_NAME,
    role: "owner",
    owner_principal_id: None,
};

const COLLABORATOR_SESSION: SessionPrincipal = SessionPrincipal {
    principal_id: "prn_contract_collaborator",
    kind: "human",
    display_name: "Contract Collaborator",
    role: "member",
    owner_principal_id: None,
};

const OUTSIDER_SESSION: SessionPrincipal = SessionPrincipal {
    principal_id: "prn_contract_outsider",
    kind: "human",
    display_name: "Contract Outsider",
    role: "member",
    owner_principal_id: None,
};

/// Deterministic XorShift64 generator for reproducible schema-driven property tests.
struct XorShift64 {
    state: u64,
}

impl XorShift64 {
    const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.state = x;
        x
    }

    fn range(&mut self, upper_exclusive: usize) -> usize {
        (self.next_u64() as usize) % upper_exclusive
    }

    fn choose<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.range(items.len())]
    }

    fn pick_ascii(&mut self, alphabet: &[u8], len: usize) -> String {
        let mut out = String::with_capacity(len);
        for _ in 0..len {
            let byte = *self.choose(alphabet);
            out.push(char::from(byte));
        }
        out
    }
}

/// RAII guard removing the isolated temp directory only AFTER services and SQLite pool drop.
struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Isolated, private (`0700`/`0600`), file-backed SQLite synthetic qualification context.
/// Declaration order is deliberate: `services` (stopping the dispatcher and releasing
/// exclusive store ownership), `preferences`, and `pool` drop before `_temp_root` deletes files.
struct IsolatedContractApp {
    services: ServerServices,
    preferences: PreferenceStore,
    pool: SqlitePool,
    config: AppConfig,
    _temp_root: TempDirGuard,
}

impl IsolatedContractApp {
    async fn boot() -> Self {
        let temp_root = create_unique_private_temp_dir();
        let home = temp_root.join("home");
        create_private_dir(&home);
        assert_disjoint_from_env_home(&home);

        let config = AppConfig::new(&home, Mode::Synthetic);
        for root in [&config.synthetic_root, &config.live_root] {
            create_private_dir(root);
            for leaf in ["data", "cache", "runtime"] {
                create_private_dir(&root.join(leaf));
            }
        }
        write_private_file(
            &config.synthetic_root.join("config.toml"),
            "mode = \"synthetic\"\n",
        );
        write_private_file(&config.live_root.join("config.toml"), "mode = \"live\"\n");
        let env_marker = format!(
            "{{\"application_version\":\"{APPLICATION_VERSION}\",\"schema_version\":{STORE_SCHEMA_VERSION},\"default_mode\":\"synthetic\"}}\n"
        );
        write_private_file(&config.home.join("environment.json"), &env_marker);

        assert!(config.modes_are_isolated());
        assert!(config.modes_are_physically_isolated());
        assert!(config.state_paths_are_safe());

        let store_path = config.store_path();
        let ownership = acquire_local_ownership(&store_path).expect("acquire store ownership");
        let pool = open_local(&store_path, true)
            .await
            .expect("open synthetic sqlite store");
        let inspection = migrations::inspect(&pool)
            .await
            .expect("inspect migrated store");
        assert_eq!(inspection.version, STORE_SCHEMA_VERSION);

        let preferences = PreferenceStore::new(pool.clone());
        let prepared = initialize_services_with_ownership_and_preferences(
            &config,
            Arc::new(ownership),
            preferences.clone(),
        )
        .await
        .expect("initialize production services");

        // Seed collaborator, outsider, and secondary room in the same isolated migrated store.
        for principal in [COLLABORATOR_SESSION, OUTSIDER_SESSION] {
            sqlx::query(
                "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at) \
                 VALUES (?, 'human', ?, ?)",
            )
            .bind(principal.principal_id)
            .bind(principal.display_name)
            .bind(SEED_CREATED_AT)
            .execute(&pool)
            .await
            .expect("seed synthetic principal");
        }

        sqlx::query(
            "INSERT OR IGNORE INTO rooms (id, owner_principal_id, title, created_at) \
             VALUES (?, ?, ?, ?)",
        )
        .bind(SECONDARY_ROOM_ID)
        .bind(LOCAL_OWNER_PRINCIPAL_ID)
        .bind(PRIVATE_SECRET_ROOM_TITLE)
        .bind(SEED_CREATED_AT)
        .execute(&pool)
        .await
        .expect("seed secondary room");

        sqlx::query(
            "INSERT OR IGNORE INTO room_members (room_id, principal_id, role) \
             VALUES (?, ?, 'owner')",
        )
        .bind(SECONDARY_ROOM_ID)
        .bind(LOCAL_OWNER_PRINCIPAL_ID)
        .execute(&pool)
        .await
        .expect("seed secondary room owner membership");

        sqlx::query(
            "INSERT OR IGNORE INTO room_members (room_id, principal_id, role) \
             VALUES (?, ?, 'member')",
        )
        .bind(SECONDARY_ROOM_ID)
        .bind(COLLABORATOR_SESSION.principal_id)
        .execute(&pool)
        .await
        .expect("seed secondary room collaborator membership");

        let services = prepared
            .start_dispatcher()
            .with_progress_schedule(ProgressSchedule::ObservationWindow(Duration::ZERO));

        let report = HealthReport::for_config(&config, &LiveDependencies::default());
        assert_eq!(report.status, HealthStatus::Ok);
        assert!(report.synthetic_isolated);
        assert!(!config.live_root.join("store.sqlite3").exists());

        Self {
            services,
            preferences,
            pool,
            config,
            _temp_root: TempDirGuard(temp_root),
        }
    }

    fn router_for(&self, principal: SessionPrincipal, secret: &str) -> Router {
        let auth =
            AuthState::from_bootstrap_secret_for_principal(secret, Mode::Synthetic, principal);
        router_with_auth_and_services(
            self.config.clone(),
            LiveDependencies::default(),
            auth,
            self.services.clone(),
        )
    }

    async fn bootstrap_client(
        &self,
        principal: SessionPrincipal,
        secret: &str,
    ) -> (Router, String, Value) {
        let router = self.router_for(principal, secret);
        let (status, headers, body) = send_json(
            &router,
            Method::POST,
            "/api/v1/session/bootstrap",
            Some(json!({ "secret": secret })),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "bootstrap must succeed: {body}");
        assert_cache_control_no_store(&headers);
        let set_cookie = headers
            .get(SET_COOKIE)
            .and_then(|value| value.to_str().ok())
            .expect("bootstrap Set-Cookie header");
        let (cookie_pair, credential) = validate_set_cookie_header(set_cookie, &body.to_string());
        validate_session_schema(&body, Some(&credential));
        (router, cookie_pair, body)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProblemClass {
    Validation,
    Unauthorized,
    BootstrapUnauthorized,
    Forbidden,
    NotFound,
    SubmissionConflict,
    StaleRevisionConflict,
    Unavailable,
}

async fn send_raw(router: &Router, request: Request<Body>) -> (StatusCode, HeaderMap, Vec<u8>) {
    let response = router
        .clone()
        .oneshot(request)
        .await
        .expect("router dispatch");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), MAX_BODY_BYTES)
        .await
        .expect("read response body");
    (status, headers, bytes.to_vec())
}

async fn send_json(
    router: &Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
    cookie: Option<&str>,
) -> (StatusCode, HeaderMap, Value) {
    let mut builder = Request::builder()
        .method(method.clone())
        .uri(uri)
        .header(HOST, SYNTHETIC_HOST);
    if method != Method::GET {
        builder = builder.header(ORIGIN, SYNTHETIC_ORIGIN);
    }
    if let Some(cookie) = cookie {
        builder = builder.header(COOKIE, cookie);
    }
    let request = match body {
        Some(payload) => builder
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(
                serde_json::to_vec(&payload).expect("serialize JSON request"),
            ))
            .expect("build JSON request"),
        None => builder.body(Body::empty()).expect("build empty request"),
    };
    let (status, headers, bytes) = send_raw(router, request).await;
    let parsed: Value = serde_json::from_slice(&bytes).unwrap_or_else(|error| {
        panic!(
            "response from {uri} ({status}) was not valid JSON: {error}; raw={:?}",
            String::from_utf8_lossy(&bytes)
        )
    });
    (status, headers, parsed)
}

fn assert_cache_control_no_store(headers: &HeaderMap) {
    assert_eq!(
        headers
            .get(CACHE_CONTROL)
            .and_then(|value| value.to_str().ok()),
        Some("no-store"),
        "Cache-Control must be exactly no-store; headers={headers:?}"
    );
}

fn assert_exact_object_keys(value: &Value, expected: &[&str], optional: &[&str], context: &str) {
    let object = value
        .as_object()
        .unwrap_or_else(|| panic!("{context}: expected JSON object, got {value}"));
    let actual: BTreeSet<&str> = object.keys().map(String::as_str).collect();
    let required: BTreeSet<&str> = expected.iter().copied().collect();
    let allowed: BTreeSet<&str> = expected.iter().chain(optional.iter()).copied().collect();
    for key in &required {
        assert!(
            actual.contains(key),
            "{context}: missing required key {key:?} in {object:?}"
        );
    }
    for key in &actual {
        assert!(
            allowed.contains(key),
            "{context}: unexpected extra key {key:?} (additionalProperties: false) in {object:?}"
        );
    }
}

fn is_contract_identifier(value: &str) -> bool {
    let Some((prefix, suffix)) = value.split_once('_') else {
        return false;
    };
    let valid_prefix = prefix
        .bytes()
        .next()
        .is_some_and(|byte| byte.is_ascii_lowercase())
        && prefix
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit());
    let valid_suffix = suffix
        .bytes()
        .next()
        .is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        && suffix.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'.' | b'-')
        });
    valid_prefix && valid_suffix
}

fn is_canonical_utc_timestamp(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() < 20 || !value.ends_with('Z') {
        return false;
    }
    let valid_fixed_positions = bytes[0..4].iter().all(u8::is_ascii_digit)
        && bytes[4] == b'-'
        && bytes[5..7].iter().all(u8::is_ascii_digit)
        && bytes[7] == b'-'
        && bytes[8..10].iter().all(u8::is_ascii_digit)
        && bytes[10] == b'T'
        && bytes[11..13].iter().all(u8::is_ascii_digit)
        && bytes[13] == b':'
        && bytes[14..16].iter().all(u8::is_ascii_digit)
        && bytes[16] == b':'
        && bytes[17..19].iter().all(u8::is_ascii_digit);
    if !valid_fixed_positions {
        return false;
    }
    let fractional = &bytes[19..bytes.len() - 1];
    if !fractional.is_empty()
        && !(fractional.len() >= 2
            && fractional[0] == b'.'
            && fractional[1..].iter().all(u8::is_ascii_digit))
    {
        return false;
    }
    DateTime::parse_from_rfc3339(value).is_ok()
}

fn assert_safe_problem_text(text: &str, sensitive_inputs: &[&str], context: &str) {
    assert!(
        !text.is_empty() && text.chars().count() <= 240,
        "{context}: length outside 1..=240: {text:?}"
    );
    let lower = text.to_ascii_lowercase();
    for forbidden in ["secret", "token", "password", "cookie", "bearer"] {
        assert!(
            !lower.contains(forbidden),
            "{context}: contains contract-forbidden word {forbidden:?}: {text:?}"
        );
    }
    assert!(
        !lower.contains("submitted value") && !lower.contains("value was"),
        "{context}: contains forbidden echo phrase: {text:?}"
    );
    for sensitive in sensitive_inputs {
        if !sensitive.is_empty() {
            assert!(
                !text.contains(sensitive),
                "{context}: leaked submitted input {sensitive:?} in {text:?}"
            );
        }
    }
}

fn validate_rfc9457_problem(
    status: StatusCode,
    headers: &HeaderMap,
    body: &Value,
    class: ProblemClass,
    sensitive_inputs: &[&str],
) {
    assert_eq!(
        headers
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
        Some("application/problem+json"),
        "RFC 9457 problem must use application/problem+json; body={body}"
    );
    assert_cache_control_no_store(headers);

    let (expected_status, expected_type, expected_title, expected_detail, allowed_codes): (
        u16,
        &str,
        &str,
        &str,
        &[&str],
    ) = match class {
        ProblemClass::Validation => (
            400,
            "https://terminalq.local/problems/validation-error",
            "Validation failed",
            "Request validation failed; field identifiers and safe messages are listed in errors.",
            &["validation_error"],
        ),
        ProblemClass::Unauthorized => (
            401,
            "https://terminalq.local/problems/unauthorized",
            "Unauthorized",
            "A valid application session is required.",
            &["unauthorized"],
        ),
        ProblemClass::BootstrapUnauthorized => (
            401,
            "https://terminalq.local/problems/bootstrap-unauthorized",
            "Unauthorized",
            "Bootstrap exchange failed; no credential was issued.",
            &["unauthorized", "invalid_bootstrap_secret"],
        ),
        ProblemClass::Forbidden => (
            403,
            "https://terminalq.local/problems/forbidden",
            "Forbidden",
            "Request host, origin or authorization is not permitted.",
            &["forbidden_host", "forbidden_origin", "forbidden"],
        ),
        ProblemClass::NotFound => (
            404,
            "https://terminalq.local/problems/not-found",
            "Not found",
            "The requested resource is not available.",
            &["room_not_found", "not_found"],
        ),
        ProblemClass::SubmissionConflict => (
            409,
            "https://terminalq.local/problems/submission-conflict",
            "Conflict",
            "The submission could not be accepted because of a conflict.",
            &["conflicting_idempotency_key", "stale_revision"],
        ),
        ProblemClass::StaleRevisionConflict => (
            409,
            "https://terminalq.local/problems/stale-revision-conflict",
            "Conflict",
            "The preferences revision is stale.",
            &["stale_revision"],
        ),
        ProblemClass::Unavailable => (
            503,
            "https://terminalq.local/problems/unavailable",
            "Service unavailable",
            "The store is temporarily unavailable.",
            &["store_unavailable"],
        ),
    };

    assert_eq!(
        status.as_u16(),
        expected_status,
        "HTTP status mismatch: {body}"
    );
    if class == ProblemClass::Validation {
        assert_exact_object_keys(
            body,
            &[
                "type", "title", "status", "detail", "code", "instance", "errors",
            ],
            &[],
            "ValidationProblem",
        );
    } else {
        // Exact-key check with empty optional slice already forbids `errors` per OpenAPI `not: required: [errors]`.
        assert_exact_object_keys(
            body,
            &["type", "title", "status", "detail", "code", "instance"],
            &[],
            "NonValidationProblem",
        );
    }

    assert_eq!(body["status"].as_u64(), Some(u64::from(expected_status)));
    assert_eq!(body["type"].as_str(), Some(expected_type));
    assert_eq!(body["title"].as_str(), Some(expected_title));
    assert_eq!(body["detail"].as_str(), Some(expected_detail));

    let code = body["code"].as_str().expect("problem code string");
    assert!(
        allowed_codes.contains(&code),
        "problem code {code:?} not in {allowed_codes:?}; body={body}"
    );
    let instance = body["instance"].as_str().expect("problem instance string");
    assert!(
        instance.starts_with('/')
            && instance.len() <= 240
            && instance.bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'_' | b'.' | b'-')
            }),
        "problem instance violates contract pattern ^/[A-Za-z0-9_./-]*$: {instance:?}"
    );
    for sensitive in sensitive_inputs {
        if !sensitive.is_empty() {
            assert!(
                !instance.contains(sensitive),
                "problem.instance leaked sensitive input {sensitive:?}: {instance:?}"
            );
        }
    }

    if class == ProblemClass::Validation {
        let errors = body["errors"].as_array().expect("validation errors array");
        assert!(
            !errors.is_empty(),
            "validation errors must have minItems: 1"
        );
        for item in errors {
            assert_exact_object_keys(
                item,
                &["field", "code", "message"],
                &[],
                "ProblemFieldError",
            );
            let field = item["field"].as_str().expect("field string");
            assert!(
                !field.is_empty()
                    && field.len() <= 120
                    && field.bytes().next().is_some_and(|byte| {
                        byte == b'$' || byte.is_ascii_alphabetic() || byte == b'_'
                    })
                    && field.bytes().all(|byte| {
                        byte.is_ascii_alphanumeric()
                            || matches!(byte, b'$' | b'_' | b'.' | b'[' | b']' | b'-')
                    }),
                "invalid ProblemFieldError.field: {field:?}"
            );
            let field_code = item["code"].as_str().expect("field error code");
            assert!(
                field_code
                    .bytes()
                    .next()
                    .is_some_and(|byte| byte.is_ascii_lowercase())
                    && field_code.bytes().all(|byte| {
                        byte.is_ascii_lowercase()
                            || byte.is_ascii_digit()
                            || matches!(byte, b'_' | b'.')
                    }),
                "invalid ProblemFieldError.code: {field_code:?}"
            );
            let message = item["message"].as_str().expect("field error message");
            assert_safe_problem_text(message, sensitive_inputs, "ProblemFieldError.message");
        }
    }
}

fn validate_set_cookie_header(header_value: &str, response_body: &str) -> (String, String) {
    let mut parts = header_value.split(';').map(str::trim);
    let cookie_pair = parts.next().expect("cookie name=value pair");
    let credential = cookie_pair
        .strip_prefix("tq_session=")
        .expect("cookie must be named tq_session");
    assert_eq!(
        credential.len(),
        64,
        "session credential must be 64 opaque hex chars"
    );
    assert!(
        credential
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
        "session credential must be lowercase hex"
    );
    let attrs: BTreeSet<&str> = parts.collect();
    assert!(attrs.contains("HttpOnly"), "missing HttpOnly in Set-Cookie");
    assert!(
        attrs.contains("SameSite=Strict"),
        "missing SameSite=Strict in Set-Cookie"
    );
    assert!(
        attrs.contains("Path=/api/v1"),
        "missing exact Path=/api/v1 in Set-Cookie"
    );
    assert_eq!(attrs.len(), 3, "unexpected Set-Cookie attributes");
    assert!(
        !response_body.contains(credential),
        "opaque session credential must never appear in response JSON"
    );
    (cookie_pair.to_owned(), credential.to_owned())
}

fn validate_session_schema(body: &Value, credential: Option<&str>) {
    assert_exact_object_keys(
        body,
        &["session_id", "principal", "mode", "issued_at", "expires_at"],
        &[],
        "Session",
    );
    let session_id = body["session_id"].as_str().expect("session_id string");
    assert!(
        session_id.starts_with("ses_") && is_contract_identifier(session_id),
        "invalid session_id: {session_id:?}"
    );
    if let Some(credential) = credential {
        assert_ne!(session_id, credential);
        assert!(!session_id.contains(credential));
    }
    let mode = body["mode"].as_str().expect("session mode");
    assert!(
        matches!(mode, "synthetic" | "live"),
        "invalid mode: {mode:?}"
    );

    let issued_at = body["issued_at"].as_str().expect("issued_at");
    let expires_at = body["expires_at"].as_str().expect("expires_at");
    assert!(
        is_canonical_utc_timestamp(issued_at),
        "bad issued_at: {issued_at}"
    );
    assert!(
        is_canonical_utc_timestamp(expires_at),
        "bad expires_at: {expires_at}"
    );
    let issued_dt = DateTime::parse_from_rfc3339(issued_at).expect("parse issued_at");
    let expires_dt = DateTime::parse_from_rfc3339(expires_at).expect("parse expires_at");
    assert!(
        expires_dt > issued_dt,
        "expires_at must be strictly after issued_at"
    );

    let principal = &body["principal"];
    assert_exact_object_keys(
        principal,
        &[
            "principal_id",
            "kind",
            "display_name",
            "role",
            "owner_principal_id",
        ],
        &["handle"],
        "Principal",
    );
    let principal_id = principal["principal_id"].as_str().expect("principal_id");
    assert!(
        is_contract_identifier(principal_id),
        "bad principal_id: {principal_id}"
    );
    let kind = principal["kind"].as_str().expect("principal kind");
    let role = principal["role"].as_str().expect("principal role");
    match kind {
        "human" => {
            assert!(
                matches!(role, "owner" | "member"),
                "human role invalid: {role}"
            );
            assert!(
                principal["owner_principal_id"].is_null(),
                "human owner_principal_id must be null"
            );
        }
        "bot" => {
            assert_eq!(role, "bot");
            let owner = principal["owner_principal_id"]
                .as_str()
                .expect("bot owner_principal_id must be string");
            assert!(owner.starts_with("prn_") && is_contract_identifier(owner));
        }
        other => panic!("unexpected principal.kind: {other:?}"),
    }
}

fn validate_preferences_schema(body: &Value) {
    assert_exact_object_keys(
        body,
        &[
            "principal_id",
            "last_selected_room_id",
            "last_selected_status",
            "unavailable_notice",
            "revision",
            "updated_at",
        ],
        &[],
        "Preferences",
    );
    assert!(is_contract_identifier(
        body["principal_id"].as_str().expect("principal_id")
    ));
    let revision = body["revision"].as_i64().expect("preferences revision");
    assert!(revision >= 0, "preferences revision must be >= 0");
    assert!(is_canonical_utc_timestamp(
        body["updated_at"].as_str().expect("updated_at")
    ));
    let status = body["last_selected_status"]
        .as_str()
        .expect("last_selected_status");
    match status {
        "available" => {
            let room_id = body["last_selected_room_id"]
                .as_str()
                .expect("available preference must have non-null last_selected_room_id");
            assert!(is_contract_identifier(room_id));
            assert!(body["unavailable_notice"].is_null());
        }
        "unavailable" => {
            let room_id = body["last_selected_room_id"]
                .as_str()
                .expect("unavailable preference must retain last_selected_room_id");
            assert!(is_contract_identifier(room_id));
            let notice = body["unavailable_notice"]
                .as_str()
                .expect("unavailable preference must carry safe notice");
            assert!(!notice.is_empty());
        }
        "none" => {
            assert!(body["last_selected_room_id"].is_null());
            assert!(body["unavailable_notice"].is_null());
        }
        other => panic!("unexpected last_selected_status: {other:?}"),
    }
}

fn validate_principal_summary(value: &Value, context: &str) {
    assert_exact_object_keys(
        value,
        &["principal_id", "kind", "display_name"],
        &["handle"],
        context,
    );
    assert!(is_contract_identifier(
        value["principal_id"].as_str().expect("principal_id")
    ));
    assert!(matches!(value["kind"].as_str(), Some("human" | "bot")));
    assert!(
        !value["display_name"]
            .as_str()
            .expect("display_name")
            .is_empty()
    );
}

fn validate_filing_progress(value: &Value, context: &str) {
    assert_exact_object_keys(
        value,
        &[
            "submission_id",
            "room_id",
            "status",
            "steps",
            "started_at",
            "completed_at",
            "scope_explanation",
        ],
        &[],
        context,
    );
    assert!(is_contract_identifier(
        value["submission_id"].as_str().expect("submission_id")
    ));
    assert!(is_contract_identifier(
        value["room_id"].as_str().expect("room_id")
    ));
    assert!(is_canonical_utc_timestamp(
        value["started_at"].as_str().expect("started_at")
    ));
    if let Some(completed_at) = value["completed_at"].as_str() {
        assert!(is_canonical_utc_timestamp(completed_at));
    } else {
        assert!(value["completed_at"].is_null());
    }
    let steps = value["steps"].as_array().expect("filing steps array");
    for step in steps {
        assert_exact_object_keys(
            step,
            &["step_id", "label", "status", "started_at", "completed_at"],
            &[],
            "FilingStep",
        );
        assert!(is_contract_identifier(
            step["step_id"].as_str().expect("step_id")
        ));
        assert!(
            step["label"]
                .as_str()
                .is_some_and(|label| !label.is_empty()),
            "FilingStep.label must be a non-empty string"
        );
        assert!(matches!(
            step["status"].as_str(),
            Some("pending" | "active" | "complete" | "skipped")
        ));
        for ts_field in ["started_at", "completed_at"] {
            if let Some(ts) = step[ts_field].as_str() {
                assert!(
                    is_canonical_utc_timestamp(ts),
                    "FilingStep.{ts_field} is not canonical UTC: {ts:?}"
                );
            } else {
                assert!(
                    step[ts_field].is_null(),
                    "FilingStep.{ts_field} must be string or null"
                );
            }
        }
    }
    match value["status"].as_str().expect("filing.status") {
        "filed" => assert!(value["scope_explanation"].is_null()),
        "unsupported" => assert!(
            value["scope_explanation"]
                .as_str()
                .is_some_and(|text| !text.is_empty())
        ),
        other => panic!("unexpected filing.status: {other:?}"),
    }
}

fn validate_submission_result_schema(body: &Value) {
    assert_exact_object_keys(
        body,
        &[
            "submission_id",
            "room_id",
            "status",
            "scope_explanation",
            "revision",
            "filing",
            "dispatches",
            "artifact_ids",
            "lede",
            "generated_at",
        ],
        &[],
        "SubmissionResult",
    );
    assert!(is_contract_identifier(
        body["submission_id"].as_str().expect("submission_id")
    ));
    assert!(is_contract_identifier(
        body["room_id"].as_str().expect("room_id")
    ));
    assert!(body["revision"].as_u64().is_some());
    assert!(is_canonical_utc_timestamp(
        body["generated_at"].as_str().expect("generated_at")
    ));
    validate_filing_progress(&body["filing"], "SubmissionResult.filing");
    let dispatches = body["dispatches"].as_array().expect("dispatches array");
    for dispatch in dispatches {
        assert_exact_object_keys(
            dispatch,
            &["contribution_id", "author", "title", "summary", "stance"],
            &[],
            "DispatchSummary",
        );
        assert!(is_contract_identifier(
            dispatch["contribution_id"]
                .as_str()
                .expect("contribution_id")
        ));
        validate_principal_summary(&dispatch["author"], "DispatchSummary.author");
        assert!(matches!(
            dispatch["stance"].as_str(),
            Some("supports" | "challenges" | "neutral")
        ));
    }
    let artifact_ids = body["artifact_ids"].as_array().expect("artifact_ids array");
    for id in artifact_ids {
        assert!(is_contract_identifier(id.as_str().expect("artifact_id")));
    }

    match body["status"].as_str().expect("submission status") {
        "filed" => {
            assert!(body["scope_explanation"].is_null());
            assert!(body["lede"].as_str().is_some_and(|lede| !lede.is_empty()));
            assert!(
                !dispatches.is_empty(),
                "filed submission must include dispatches"
            );
            assert!(
                !artifact_ids.is_empty(),
                "filed submission must include artifact_ids"
            );
            assert_eq!(body["filing"]["status"].as_str(), Some("filed"));
            assert!(body["filing"]["scope_explanation"].is_null());
        }
        "unsupported" => {
            assert!(
                body["scope_explanation"]
                    .as_str()
                    .is_some_and(|text| !text.is_empty())
            );
            assert!(body["lede"].is_null());
            assert!(dispatches.is_empty());
            assert!(artifact_ids.is_empty());
            assert_eq!(body["filing"]["status"].as_str(), Some("unsupported"));
            assert!(
                body["filing"]["scope_explanation"]
                    .as_str()
                    .is_some_and(|text| !text.is_empty())
            );
        }
        other => panic!("unexpected SubmissionResult.status: {other:?}"),
    }
}

fn validate_room_snapshot_schema(body: &Value) {
    assert_exact_object_keys(
        body,
        &[
            "room",
            "mode",
            "synthetic",
            "revision",
            "watermark",
            "participants",
            "contributions",
            "artifacts",
            "evidence",
            "counts",
            "generated_at",
        ],
        &["filing"],
        "RoomSnapshot",
    );
    assert!(matches!(body["mode"].as_str(), Some("synthetic" | "live")));
    assert!(body["synthetic"].is_boolean());
    assert!(is_canonical_utc_timestamp(
        body["generated_at"]
            .as_str()
            .expect("snapshot generated_at")
    ));

    let room = &body["room"];
    assert_exact_object_keys(
        room,
        &[
            "room_id",
            "title",
            "profile",
            "owner_principal_id",
            "revision",
            "created_at",
        ],
        &[],
        "RoomDescriptor",
    );
    let room_id = room["room_id"].as_str().expect("room.room_id");
    assert!(is_contract_identifier(room_id));
    assert!(matches!(
        room["profile"].as_str(),
        Some("night_wire" | "general")
    ));
    assert!(is_contract_identifier(
        room["owner_principal_id"]
            .as_str()
            .expect("owner_principal_id")
    ));
    assert!(is_canonical_utc_timestamp(
        room["created_at"].as_str().expect("room.created_at")
    ));
    assert_eq!(
        body["revision"].as_u64(),
        room["revision"].as_u64(),
        "snapshot.revision must match snapshot.room.revision"
    );

    let watermark = &body["watermark"];
    assert_exact_object_keys(watermark, &["event_seq", "captured_at"], &[], "Watermark");
    assert!(watermark["event_seq"].as_i64().is_some_and(|seq| seq >= 0));
    assert!(is_canonical_utc_timestamp(
        watermark["captured_at"].as_str().expect("captured_at")
    ));

    let participants = body["participants"].as_array().expect("participants array");
    let mut human_count = 0usize;
    let mut bot_count = 0usize;
    for participant in participants {
        assert_exact_object_keys(
            participant,
            &[
                "principal_id",
                "kind",
                "display_name",
                "role",
                "status",
                "joined_at",
            ],
            &["handle", "specialty"],
            "Participant",
        );
        assert!(is_contract_identifier(
            participant["principal_id"].as_str().expect("principal_id")
        ));
        match participant["kind"].as_str().expect("participant kind") {
            "human" => human_count += 1,
            "bot" => bot_count += 1,
            other => panic!("unexpected participant kind: {other:?}"),
        }
        assert!(matches!(
            participant["role"].as_str(),
            Some("owner" | "member" | "bot")
        ));
        assert!(matches!(
            participant["status"].as_str(),
            Some("active" | "invited" | "removed")
        ));
        assert!(is_canonical_utc_timestamp(
            participant["joined_at"].as_str().expect("joined_at")
        ));
        if let Some(handle) = participant.get("handle") {
            assert!(
                handle.as_str().is_some_and(|text| !text.is_empty()),
                "participant.handle must be a non-empty string when present"
            );
        }
        if let Some(specialty) = participant.get("specialty") {
            assert!(
                specialty.is_null() || specialty.as_str().is_some_and(|text| !text.is_empty()),
                "participant.specialty must be null or a non-empty string when present"
            );
        }
    }

    let evidence = body["evidence"].as_array().expect("evidence array");
    let mut evidence_ids = BTreeSet::new();
    for item in evidence {
        assert_exact_object_keys(
            item,
            &[
                "evidence_id",
                "room_id",
                "source_name",
                "source_kind",
                "title",
                "locator",
                "excerpt",
                "observation_time",
                "retrieved_at",
            ],
            &[],
            "EvidenceItem",
        );
        let id = item["evidence_id"].as_str().expect("evidence_id");
        assert!(is_contract_identifier(id));
        assert_eq!(item["room_id"].as_str(), Some(room_id));
        assert!(matches!(
            item["source_kind"].as_str(),
            Some("filing" | "market_data" | "portfolio" | "calculation" | "document")
        ));
        assert!(is_canonical_utc_timestamp(
            item["observation_time"].as_str().expect("observation_time")
        ));
        assert!(is_canonical_utc_timestamp(
            item["retrieved_at"].as_str().expect("retrieved_at")
        ));
        assert!(
            evidence_ids.insert(id.to_owned()),
            "duplicate evidence_id {id}"
        );
    }

    let contributions = body["contributions"]
        .as_array()
        .expect("contributions array");
    let mut prev_order = 0u64;
    let mut message_count = 0usize;
    let mut dispatch_count = 0usize;
    let mut synthesis_count = 0usize;
    for contribution in contributions {
        assert_exact_object_keys(
            contribution,
            &[
                "contribution_id",
                "room_id",
                "order",
                "author",
                "kind",
                "title",
                "summary",
                "body",
                "status",
                "revision",
                "created_at",
                "evidence_ids",
            ],
            &["stance", "linked_contribution_ids"],
            "Contribution",
        );
        assert!(is_contract_identifier(
            contribution["contribution_id"]
                .as_str()
                .expect("contribution_id")
        ));
        assert_eq!(contribution["room_id"].as_str(), Some(room_id));
        let order = contribution["order"].as_u64().expect("contribution.order");
        assert!(
            order > prev_order,
            "contributions must be strictly ascending by order ({prev_order} -> {order})"
        );
        prev_order = order;
        validate_principal_summary(&contribution["author"], "Contribution.author");
        match contribution["kind"].as_str().expect("contribution.kind") {
            "message" => message_count += 1,
            "dispatch" => dispatch_count += 1,
            "synthesis" => synthesis_count += 1,
            other => panic!("unexpected contribution.kind: {other:?}"),
        }
        assert!(matches!(
            contribution["status"].as_str(),
            Some("filing" | "filed" | "superseded")
        ));
        if let Some(stance) = contribution.get("stance") {
            assert!(
                stance.is_null()
                    || matches!(stance.as_str(), Some("supports" | "challenges" | "neutral")),
                "invalid contribution.stance: {stance}"
            );
            if contribution["kind"].as_str() == Some("message") {
                assert!(
                    stance.is_null(),
                    "human message contribution must have null stance"
                );
            }
        }
        assert!(
            contribution["revision"]
                .as_u64()
                .is_some_and(|rev| rev >= 1)
        );
        assert!(is_canonical_utc_timestamp(
            contribution["created_at"]
                .as_str()
                .expect("contribution.created_at")
        ));
        for ev_id in contribution["evidence_ids"]
            .as_array()
            .expect("contribution.evidence_ids")
        {
            let ev_id = ev_id.as_str().expect("evidence_id string");
            assert!(
                evidence_ids.contains(ev_id),
                "contribution references unknown evidence_id {ev_id:?}"
            );
        }
        if let Some(linked) = contribution.get("linked_contribution_ids") {
            let linked = linked
                .as_array()
                .expect("contribution.linked_contribution_ids must be an array when present");
            for linked_id in linked {
                assert!(
                    linked_id.as_str().is_some_and(is_contract_identifier),
                    "invalid linked_contribution_id: {linked_id}"
                );
            }
        }
    }

    let artifacts = body["artifacts"].as_array().expect("artifacts array");
    let mut dissent_count = 0usize;
    for artifact in artifacts {
        assert_eq!(artifact["room_id"].as_str(), Some(room_id));
        assert!(is_contract_identifier(
            artifact["artifact_id"].as_str().expect("artifact_id")
        ));
        assert!(artifact["revision"].as_u64().is_some_and(|rev| rev >= 1));
        assert!(is_canonical_utc_timestamp(
            artifact["created_at"]
                .as_str()
                .expect("artifact.created_at")
        ));
        assert!(matches!(
            artifact["status"].as_str(),
            Some("current" | "superseded")
        ));
        match artifact["kind"].as_str().expect("artifact.kind") {
            "briefing" => {
                assert_exact_object_keys(
                    artifact,
                    &[
                        "artifact_id",
                        "room_id",
                        "kind",
                        "revision",
                        "created_at",
                        "title",
                        "lede",
                        "version",
                        "status",
                        "contribution_ids",
                        "evidence_ids",
                    ],
                    &["supersedes"],
                    "BriefingArtifact",
                );
                assert!(artifact["version"].as_u64().is_some_and(|ver| ver >= 1));
                if let Some(supersedes) = artifact.get("supersedes") {
                    assert!(
                        supersedes.is_null()
                            || supersedes.as_str().is_some_and(is_contract_identifier),
                        "briefing.supersedes must be null or contract identifier: {supersedes}"
                    );
                }
                for ctb_id in artifact["contribution_ids"]
                    .as_array()
                    .expect("briefing.contribution_ids")
                {
                    assert!(
                        ctb_id.as_str().is_some_and(is_contract_identifier),
                        "invalid briefing contribution_id: {ctb_id}"
                    );
                }
                for ev_id in artifact["evidence_ids"]
                    .as_array()
                    .expect("briefing.evidence_ids")
                {
                    let ev_id = ev_id.as_str().expect("evidence_id");
                    assert!(
                        evidence_ids.contains(ev_id),
                        "briefing references unknown evidence_id {ev_id:?}"
                    );
                }
            }
            "verdict" => {
                assert_exact_object_keys(
                    artifact,
                    &[
                        "artifact_id",
                        "room_id",
                        "kind",
                        "revision",
                        "created_at",
                        "verdict",
                        "verdict_code",
                        "confidence_label",
                        "dissent",
                        "status",
                    ],
                    &[],
                    "VerdictArtifact",
                );
                let dissent_items = artifact["dissent"].as_array().expect("verdict.dissent");
                dissent_count += dissent_items.len();
                for dissent in dissent_items {
                    assert_exact_object_keys(
                        dissent,
                        &[
                            "dissent_id",
                            "contributor",
                            "label",
                            "position",
                            "rationale",
                            "evidence_ids",
                        ],
                        &[],
                        "DissentItem",
                    );
                    assert!(is_contract_identifier(
                        dissent["dissent_id"].as_str().expect("dissent_id")
                    ));
                    validate_principal_summary(&dissent["contributor"], "DissentItem.contributor");
                    assert!(matches!(
                        dissent["label"].as_str(),
                        Some("challenge" | "objection")
                    ));
                    for ev_id in dissent["evidence_ids"]
                        .as_array()
                        .expect("dissent.evidence_ids")
                    {
                        let ev_id = ev_id.as_str().expect("dissent evidence_id");
                        assert!(
                            evidence_ids.contains(ev_id),
                            "dissent references unknown evidence_id {ev_id:?}"
                        );
                    }
                }
            }
            other => panic!("unexpected artifact.kind in Night Wire snapshot: {other:?}"),
        }
    }

    if let Some(filing) = body.get("filing") {
        validate_filing_progress(filing, "RoomSnapshot.filing");
    }

    // Server-computed SnapshotCounts arithmetic invariants.
    let counts = &body["counts"];
    assert_exact_object_keys(
        counts,
        &[
            "participants",
            "human_participants",
            "bot_participants",
            "contributions",
            "messages",
            "dispatches",
            "syntheses",
            "evidence_items",
            "dissent_items",
        ],
        &[],
        "SnapshotCounts",
    );
    assert_eq!(
        counts["participants"].as_u64(),
        Some(participants.len() as u64)
    );
    assert_eq!(
        counts["human_participants"].as_u64(),
        Some(human_count as u64)
    );
    assert_eq!(counts["bot_participants"].as_u64(), Some(bot_count as u64));
    assert_eq!(
        counts["contributions"].as_u64(),
        Some(contributions.len() as u64)
    );
    assert_eq!(counts["messages"].as_u64(), Some(message_count as u64));
    assert_eq!(counts["dispatches"].as_u64(), Some(dispatch_count as u64));
    assert_eq!(counts["syntheses"].as_u64(), Some(synthesis_count as u64));
    assert_eq!(
        counts["evidence_items"].as_u64(),
        Some(evidence.len() as u64)
    );
    assert_eq!(counts["dissent_items"].as_u64(), Some(dissent_count as u64));
}

/// Validates a JSON object strictly against `contracts/openapi.yaml#/components/schemas/Health`.
fn validate_openapi_health_schema(body: &Value) -> Result<(), String> {
    let Some(object) = body.as_object() else {
        return Err("Health must be a JSON object".to_owned());
    };
    let required = [
        "status",
        "mode",
        "app_version",
        "schema_version",
        "startup_stage",
        "synthetic",
        "live_configured",
        "remediation",
        "generated_at",
    ];
    let optional = [
        "live_providers",
        "instance_id",
        "domain_model_version",
        "store_configured",
        "synthetic_isolated",
    ];
    let actual: BTreeSet<&str> = object.keys().map(String::as_str).collect();
    let req_set: BTreeSet<&str> = required.into_iter().collect();
    let allowed: BTreeSet<&str> = req_set
        .iter()
        .copied()
        .chain(optional.into_iter())
        .collect();
    let missing: Vec<&str> = req_set.difference(&actual).copied().collect();
    let extras: Vec<&str> = actual.difference(&allowed).copied().collect();
    if !missing.is_empty() || !extras.is_empty() {
        return Err(format!(
            "Health keys mismatch: missing={missing:?}, extras={extras:?}"
        ));
    }
    if !matches!(
        body["status"].as_str(),
        Some("ok" | "degraded" | "unconfigured")
    ) {
        return Err(format!("invalid Health.status: {}", body["status"]));
    }
    if !matches!(body["mode"].as_str(), Some("synthetic" | "live")) {
        return Err(format!("invalid Health.mode: {}", body["mode"]));
    }
    if !body["app_version"]
        .as_str()
        .is_some_and(|version| !version.is_empty())
    {
        return Err("Health.app_version must be a non-empty string".to_owned());
    }
    if body["schema_version"].as_u64().is_none() {
        return Err("Health.schema_version must be an integer >= 0".to_owned());
    }
    if !matches!(
        body["startup_stage"].as_str(),
        Some("initializing" | "migrating" | "ready" | "degraded" | "failed")
    ) {
        return Err(format!(
            "invalid Health.startup_stage: {}",
            body["startup_stage"]
        ));
    }
    if !body["synthetic"].is_boolean() || !body["live_configured"].is_boolean() {
        return Err("Health.synthetic and live_configured must be booleans".to_owned());
    }
    let Some(remediation) = body["remediation"].as_array() else {
        return Err("Health.remediation must be an array of strings".to_owned());
    };
    if !remediation.iter().all(Value::is_string) {
        return Err("Health.remediation items must all be strings".to_owned());
    }
    if !body["generated_at"]
        .as_str()
        .is_some_and(is_canonical_utc_timestamp)
    {
        return Err(format!(
            "invalid Health.generated_at: {}",
            body["generated_at"]
        ));
    }
    if let Some(instance_id) = object.get("instance_id") {
        if !instance_id
            .as_str()
            .is_some_and(|s| !s.is_empty() && s.len() <= 120)
        {
            return Err(format!("invalid Health.instance_id: {instance_id}"));
        }
    }
    if let Some(domain_ver) = object.get("domain_model_version") {
        if !domain_ver
            .as_str()
            .is_some_and(|s| !s.is_empty() && s.len() <= 32)
        {
            return Err(format!("invalid Health.domain_model_version: {domain_ver}"));
        }
    }
    if let Some(store_configured) = object.get("store_configured") {
        if !store_configured.is_boolean() {
            return Err("Health.store_configured must be a boolean".to_owned());
        }
    }
    if let Some(synthetic_isolated) = object.get("synthetic_isolated") {
        if !synthetic_isolated.is_boolean() {
            return Err("Health.synthetic_isolated must be a boolean".to_owned());
        }
    }
    if let Some(live_providers) = object.get("live_providers") {
        if !live_providers.is_array() {
            return Err("Health.live_providers must be an array".to_owned());
        }
    }
    Ok(())
}

/// Validates the live `HealthReport` emitted by `crates/terminalq-api/src/health.rs`.
fn validate_runtime_health_report_schema(body: &Value) {
    validate_openapi_health_schema(body)
        .expect("live HealthReport must satisfy OpenAPI Health schema");
    assert_eq!(body["status"].as_str(), Some("ok"));
    assert_eq!(body["mode"].as_str(), Some("synthetic"));
    assert_eq!(body["startup_stage"].as_str(), Some("ready"));
    assert_eq!(body["synthetic"].as_bool(), Some(true));
    assert_eq!(body["live_configured"].as_bool(), Some(false));
    let instance_id = body["instance_id"].as_str().expect("instance_id");
    assert_eq!(instance_id.len(), 16);
    assert!(
        instance_id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
        "instance_id must be 16 lowercase hex chars: {instance_id:?}"
    );
    assert_eq!(body["app_version"].as_str(), Some(APPLICATION_VERSION));
    assert_eq!(
        body["schema_version"].as_u64(),
        Some(u64::from(STORE_SCHEMA_VERSION))
    );
    assert_eq!(
        body["domain_model_version"].as_str(),
        Some(format!("{DOMAIN_MODEL_VERSION}.0.0").as_str())
    );
    assert_eq!(body["store_configured"].as_bool(), Some(true));
    assert_eq!(body["synthetic_isolated"].as_bool(), Some(true));
    assert_eq!(body["remediation"].as_array().map(Vec::len), Some(0));
}

#[test]
fn openapi_contract_anchors_match_suite_expectations() {
    for anchor in [
        "openapi: 3.1.0",
        "/api/v1/health:",
        "/api/v1/session/bootstrap:",
        "/api/v1/session:",
        "/api/v1/rooms:",
        "/api/v1/preferences:",
        "/api/v1/rooms/{room_id}/snapshot:",
        "/api/v1/rooms/{room_id}/submissions:",
        "/api/v1/rooms/{room_id}/events:",
        "CacheControlNoStore:",
        "const: 'no-store'",
        "application/problem+json:",
        "https://terminalq.local/problems/validation-error",
        "https://terminalq.local/problems/unauthorized",
        "https://terminalq.local/problems/bootstrap-unauthorized",
        "https://terminalq.local/problems/forbidden",
        "https://terminalq.local/problems/not-found",
        "https://terminalq.local/problems/submission-conflict",
        "https://terminalq.local/problems/stale-revision-conflict",
        "https://terminalq.local/problems/unavailable",
        "pattern: '^[a-z][a-z0-9]*_[a-z0-9][a-z0-9_.-]*$'",
        "pattern: '^[A-Za-z0-9][A-Za-z0-9_.:-]{7,127}$'",
        "Path=/api/v1",
    ] {
        assert!(
            OPENAPI_YAML.contains(anchor),
            "contracts/openapi.yaml drifted: missing expected contract anchor {anchor:?}"
        );
    }

    // Golden OpenAPI Health example satisfies the strict Health schema, while invalid mutations fail.
    let health_example: Value =
        serde_json::from_str(HEALTH_EXAMPLE_JSON).expect("parse contracts/examples/health.json");
    validate_openapi_health_schema(&health_example)
        .expect("contracts/examples/health.json must satisfy OpenAPI Health schema");

    let mut bad_status = health_example.clone();
    bad_status["status"] = json!("ready");
    assert!(validate_openapi_health_schema(&bad_status).is_err());

    let mut bad_remediation = health_example.clone();
    bad_remediation["remediation"] = Value::Null;
    assert!(validate_openapi_health_schema(&bad_remediation).is_err());

    let mut extra_field = health_example;
    extra_field["unexpected"] = json!(true);
    assert!(validate_openapi_health_schema(&extra_field).is_err());
}

#[tokio::test]
async fn health_session_and_headers_enforce_cache_control_cookie_and_trust_guards() {
    let app = IsolatedContractApp::boot().await;
    let router = app.router_for(OWNER_SESSION, BOOTSTRAP_SECRET);

    // Health, diagnostics, and mode endpoints report consistent mode + Cache-Control: no-store.
    let (health_status, health_headers, health_body) =
        send_json(&router, Method::GET, "/api/v1/health", None, None).await;
    assert_eq!(health_status, StatusCode::OK);
    assert_cache_control_no_store(&health_headers);
    assert_eq!(
        health_headers
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/json")
    );
    validate_runtime_health_report_schema(&health_body);
    validate_openapi_health_schema(&health_body)
        .expect("live /api/v1/health must satisfy OpenAPI Health schema strictly");

    // Protected routes reject unauthenticated requests with RFC 9457 UnauthorizedProblem.
    for (method, path) in [
        (Method::GET, "/api/v1/diagnostics"),
        (Method::GET, "/api/v1/mode"),
        (Method::GET, "/api/v1/session"),
        (Method::GET, "/api/v1/preferences"),
        (Method::GET, "/api/v1/rooms/room_night_wire/snapshot"),
    ] {
        let (status, headers, body) = send_json(&router, method, path, None, None).await;
        validate_rfc9457_problem(status, &headers, &body, ProblemClass::Unauthorized, &[]);
    }

    // Authenticated /api/v1/diagnostics and /api/v1/mode conform strictly to OpenAPI.
    let auth_router = app.router_for(OWNER_SESSION, BOOTSTRAP_SECRET);
    let (boot_status, boot_headers, _) = send_json(
        &auth_router,
        Method::POST,
        "/api/v1/session/bootstrap",
        Some(json!({ "secret": BOOTSTRAP_SECRET })),
        None,
    )
    .await;
    assert_eq!(boot_status, StatusCode::OK);
    let auth_cookie = boot_headers
        .get(SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .and_then(|raw| raw.split(';').next())
        .expect("bootstrap Set-Cookie")
        .to_owned();
    let (diag_status, diag_headers, diag_body) = send_json(
        &auth_router,
        Method::GET,
        "/api/v1/diagnostics",
        None,
        Some(&auth_cookie),
    )
    .await;
    assert_eq!(diag_status, StatusCode::OK);
    assert_cache_control_no_store(&diag_headers);
    assert_eq!(
        diag_headers.get(CONTENT_TYPE).and_then(|v| v.to_str().ok()),
        Some("application/json")
    );
    validate_runtime_health_report_schema(&diag_body);
    assert_eq!(diag_body["status"], health_body["status"]);
    assert_eq!(diag_body["mode"], health_body["mode"]);
    assert_eq!(diag_body["instance_id"], health_body["instance_id"]);

    let (mode_status, mode_headers, mode_body) = send_json(
        &auth_router,
        Method::GET,
        "/api/v1/mode",
        None,
        Some(&auth_cookie),
    )
    .await;
    assert_eq!(mode_status, StatusCode::OK);
    assert_cache_control_no_store(&mode_headers);
    assert_eq!(
        mode_headers.get(CONTENT_TYPE).and_then(|v| v.to_str().ok()),
        Some("application/json")
    );
    assert_exact_object_keys(&mode_body, &["mode", "synthetic"], &[], "ModeStatus");
    assert_eq!(mode_body["mode"].as_str(), Some("synthetic"));
    assert_eq!(mode_body["synthetic"].as_bool(), Some(true));

    // Host trust guard rejects DNS-rebinding hosts with ForbiddenProblem (`forbidden_host`).
    for bad_host in [
        "evil.example.test:7313",
        "0.0.0.0:7313",
        "127.0.0.1.evil.test:7313",
        "localhost:0",
        "user@127.0.0.1:7313",
    ] {
        let request = Request::builder()
            .method(Method::GET)
            .uri("/api/v1/health")
            .header(HOST, bad_host)
            .body(Body::empty())
            .expect("bad host request");
        let (status, headers, bytes) = send_raw(&router, request).await;
        let body: Value = serde_json::from_slice(&bytes).expect("problem JSON");
        validate_rfc9457_problem(
            status,
            &headers,
            &body,
            ProblemClass::Forbidden,
            &[bad_host],
        );
        assert_eq!(body["code"].as_str(), Some("forbidden_host"));
    }

    // Origin trust guard rejects missing, cross-origin, or mismatched-port Origin on mutating requests.
    for bad_origin in [
        None,
        Some("https://127.0.0.1:7313"),
        Some("http://127.0.0.1:7314"),
        Some("http://evil.example.test:7313"),
        Some("null"),
    ] {
        let mut builder = Request::builder()
            .method(Method::POST)
            .uri("/api/v1/session/bootstrap")
            .header(HOST, SYNTHETIC_HOST)
            .header(CONTENT_TYPE, "application/json");
        if let Some(origin) = bad_origin {
            builder = builder.header(ORIGIN, origin);
        }
        let request = builder
            .body(Body::from(format!(r#"{{"secret":"{BOOTSTRAP_SECRET}"}}"#)))
            .expect("bad origin request");
        let (status, headers, bytes) = send_raw(&router, request).await;
        let body: Value = serde_json::from_slice(&bytes).expect("problem JSON");
        let sentinels: Vec<&str> = bad_origin.into_iter().chain([BOOTSTRAP_SECRET]).collect();
        validate_rfc9457_problem(status, &headers, &body, ProblemClass::Forbidden, &sentinels);
        assert_eq!(body["code"].as_str(), Some("forbidden_origin"));
    }

    // Valid one-time bootstrap succeeds and sets HttpOnly, SameSite=Strict, Path=/api/v1 cookie.
    let (status, headers, session_body) = send_json(
        &router,
        Method::POST,
        "/api/v1/session/bootstrap",
        Some(json!({ "secret": BOOTSTRAP_SECRET })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_cache_control_no_store(&headers);
    let set_cookie = headers
        .get(SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .expect("Set-Cookie header");
    let (cookie_pair, credential) =
        validate_set_cookie_header(set_cookie, &session_body.to_string());
    validate_session_schema(&session_body, Some(&credential));

    // Replaying consumed bootstrap secret fails closed with BootstrapUnauthorizedProblem and never echoes secret.
    let (status, headers, body) = send_json(
        &router,
        Method::POST,
        "/api/v1/session/bootstrap",
        Some(json!({ "secret": BOOTSTRAP_SECRET })),
        None,
    )
    .await;
    validate_rfc9457_problem(
        status,
        &headers,
        &body,
        ProblemClass::BootstrapUnauthorized,
        &[BOOTSTRAP_SECRET, &credential],
    );
    assert_eq!(body["code"].as_str(), Some("invalid_bootstrap_secret"));
    assert!(headers.get(SET_COOKIE).is_none());

    // Public session_id handle is NEVER accepted as a session cookie credential.
    let fake_cookie = format!(
        "tq_session={}",
        session_body["session_id"].as_str().unwrap()
    );
    let (status, headers, body) = send_json(
        &router,
        Method::GET,
        "/api/v1/session",
        None,
        Some(&fake_cookie),
    )
    .await;
    validate_rfc9457_problem(
        status,
        &headers,
        &body,
        ProblemClass::Unauthorized,
        &[&fake_cookie],
    );

    // Real cookie authenticates GET /api/v1/session and returns matching non-secret Session.
    let (status, headers, current) = send_json(
        &router,
        Method::GET,
        "/api/v1/session",
        None,
        Some(&cookie_pair),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_cache_control_no_store(&headers);
    validate_session_schema(&current, Some(&credential));
    assert_eq!(current, session_body);

    // Unavailable store surface returns RFC 9457 503 UnavailableProblem (`store_unavailable`).
    let unbacked_secret = "9999999999999999999999999999999999999999999999999999999999999999";
    let unbacked_router = router_with_auth(
        app.config.clone(),
        LiveDependencies::default(),
        AuthState::from_bootstrap_secret_for_principal(
            unbacked_secret,
            Mode::Synthetic,
            OWNER_SESSION,
        ),
    );
    let (boot_status, boot_headers, boot_body) = send_json(
        &unbacked_router,
        Method::POST,
        "/api/v1/session/bootstrap",
        Some(json!({ "secret": unbacked_secret })),
        None,
    )
    .await;
    assert_eq!(boot_status, StatusCode::OK);
    let (unbacked_cookie, _) = validate_set_cookie_header(
        boot_headers.get(SET_COOKIE).unwrap().to_str().unwrap(),
        &boot_body.to_string(),
    );
    let (status, headers, body) = send_json(
        &unbacked_router,
        Method::GET,
        "/api/v1/preferences",
        None,
        Some(&unbacked_cookie),
    )
    .await;
    validate_rfc9457_problem(status, &headers, &body, ProblemClass::Unavailable, &[]);
    assert_eq!(body["code"].as_str(), Some("store_unavailable"));
}

#[tokio::test]
async fn property_driven_bootstrap_and_preferences_request_validation() {
    let app = IsolatedContractApp::boot().await;
    let bootstrap_router = app.router_for(OWNER_SESSION, BOOTSTRAP_SECRET);
    let (router, cookie, _) = app.bootstrap_client(OWNER_SESSION, BOOTSTRAP_SECRET).await;
    let mut rng = XorShift64::new(0x5060_C0DE_1234_5678);

    // 1. Bootstrap negative schema property cases (never consume valid secret and never echo sentinels).
    let bootstrap_bad_payloads = [
        (
            "/api/v1/session/bootstrap?secret=leaked_query_991",
            "application/json",
            r#"{"secret":"abc"}"#.to_owned(),
            "$query",
            "leaked_query_991",
        ),
        (
            "/api/v1/session/bootstrap",
            "text/plain",
            r#"{"secret":"text_plain_sentinel_42"}"#.to_owned(),
            "$body",
            "text_plain_sentinel_42",
        ),
        (
            "/api/v1/session/bootstrap",
            "application/json",
            "{not valid json: sentinel_bad_json}".to_owned(),
            "$body",
            "sentinel_bad_json",
        ),
        (
            "/api/v1/session/bootstrap",
            "application/json",
            r#"{"secret":"ok","extra":"unknown_field_sentinel"}"#.to_owned(),
            "$body",
            "unknown_field_sentinel",
        ),
        (
            "/api/v1/session/bootstrap",
            "application/json",
            r#"{"secret":""}"#.to_owned(),
            "secret",
            "",
        ),
        (
            "/api/v1/session/bootstrap",
            "application/json",
            format!(r#"{{"secret":"{}"}}"#, "x".repeat(1025)),
            "secret",
            "xxxxxxxxxx",
        ),
    ];
    for (uri, content_type, raw_body, expected_field, sentinel) in bootstrap_bad_payloads {
        let request = Request::builder()
            .method(Method::POST)
            .uri(uri)
            .header(HOST, SYNTHETIC_HOST)
            .header(ORIGIN, SYNTHETIC_ORIGIN)
            .header(CONTENT_TYPE, content_type)
            .body(Body::from(raw_body))
            .expect("bootstrap invalid request");
        let (status, headers, bytes) = send_raw(&bootstrap_router, request).await;
        let body: Value = serde_json::from_slice(&bytes).expect("validation problem JSON");
        validate_rfc9457_problem(
            status,
            &headers,
            &body,
            ProblemClass::Validation,
            &[sentinel],
        );
        assert_eq!(body["errors"][0]["field"].as_str(), Some(expected_field));
    }

    // 2. Generated wrong bootstrap secrets with sensitive substrings must fail closed with 401 and zero echo.
    let alphabet = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_-";
    for idx in 0..24 {
        let wrong_secret = format!(
            "SECRET_TOKEN_SENTINEL_{idx}_{}",
            rng.pick_ascii(alphabet, 18)
        );
        let (status, headers, body) = send_json(
            &bootstrap_router,
            Method::POST,
            "/api/v1/session/bootstrap",
            Some(json!({ "secret": wrong_secret })),
            None,
        )
        .await;
        validate_rfc9457_problem(
            status,
            &headers,
            &body,
            ProblemClass::BootstrapUnauthorized,
            &[&wrong_secret],
        );
        assert_eq!(body["code"].as_str(), Some("invalid_bootstrap_secret"));
    }

    // 3. Property-generated invalid room identifiers & revision types for PUT /api/v1/preferences.
    let mut bad_room_ids: Vec<String> = vec![
        String::new(),
        "no_underscore_?bad".to_owned(),
        "nounderscore".to_owned(),
        "Room_upper".to_owned(),
        "1room_digitprefix".to_owned(),
        "room_".to_owned(),
        "room__double".to_owned(),
        "room_-dash".to_owned(),
        "room_.dot".to_owned(),
        "room_UPPER".to_owned(),
        "room_has space".to_owned(),
        "room_with/slash".to_owned(),
    ];
    let bad_chars = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ !@#$%^&*()=+[]{};:,<>?/|";
    let lower_chars = b"abcdefghijklmnopqrstuvwxyz0123456789";
    for _ in 0..32 {
        let variant = rng.range(4);
        let generated = match variant {
            0 => format!(
                "{}_{}",
                rng.pick_ascii(b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789", 4),
                rng.pick_ascii(lower_chars, 6)
            ),
            1 => format!(
                "room_{}{}",
                rng.pick_ascii(lower_chars, 3),
                rng.pick_ascii(bad_chars, 2)
            ),
            2 => rng.pick_ascii(lower_chars, 12), // missing underscore separator
            _ => format!("room_-{}", rng.pick_ascii(lower_chars, 5)),
        };
        assert!(!is_contract_identifier(&generated));
        bad_room_ids.push(generated);
    }

    for bad_room in &bad_room_ids {
        let (status, headers, body) = send_json(
            &router,
            Method::PUT,
            "/api/v1/preferences",
            Some(json!({ "last_selected_room_id": bad_room })),
            Some(&cookie),
        )
        .await;
        validate_rfc9457_problem(
            status,
            &headers,
            &body,
            ProblemClass::Validation,
            &[bad_room.as_str()],
        );
        assert_eq!(
            body["errors"][0]["field"].as_str(),
            Some("last_selected_room_id")
        );
    }

    // 4. Invalid types and bounds for PUT /api/v1/preferences fields.
    let bad_pref_bodies: Vec<(Value, &str)> = vec![
        (
            json!({ "last_selected_room_id": 42 }),
            "last_selected_room_id",
        ),
        (
            json!({ "last_selected_room_id": true }),
            "last_selected_room_id",
        ),
        (
            json!({ "last_selected_room_id": [] }),
            "last_selected_room_id",
        ),
        (
            json!({ "last_selected_room_id": {} }),
            "last_selected_room_id",
        ),
        (
            json!({ "last_selected_room_id": SEED_ROOM_ID, "expected_revision": -1 }),
            "expected_revision",
        ),
        (
            json!({ "last_selected_room_id": SEED_ROOM_ID, "expected_revision": -99999 }),
            "expected_revision",
        ),
        (
            json!({ "last_selected_room_id": SEED_ROOM_ID, "expected_revision": 1.5 }),
            "expected_revision",
        ),
        (
            json!({ "last_selected_room_id": SEED_ROOM_ID, "expected_revision": "0" }),
            "expected_revision",
        ),
        (
            json!({ "last_selected_room_id": SEED_ROOM_ID, "expected_revision": null }),
            "expected_revision",
        ),
        (
            json!({ "last_selected_room_id": SEED_ROOM_ID, "expected_revision": true }),
            "expected_revision",
        ),
        (
            json!({ "last_selected_room_id": SEED_ROOM_ID, "unexpected": "sentinel_extra_77" }),
            "$body",
        ),
        (json!({}), "$body"),
    ];
    for (payload, expected_field) in bad_pref_bodies {
        let (status, headers, body) = send_json(
            &router,
            Method::PUT,
            "/api/v1/preferences",
            Some(payload),
            Some(&cookie),
        )
        .await;
        validate_rfc9457_problem(
            status,
            &headers,
            &body,
            ProblemClass::Validation,
            &["sentinel_extra_77"],
        );
        assert_eq!(body["errors"][0]["field"].as_str(), Some(expected_field));
    }
}

#[tokio::test]
async fn property_driven_submission_request_grammar_and_revision_parser() {
    let app = IsolatedContractApp::boot().await;
    let (owner_router, owner_cookie, _) =
        app.bootstrap_client(OWNER_SESSION, BOOTSTRAP_SECRET).await;
    let (outsider_router, outsider_cookie, _) = app
        .bootstrap_client(
            OUTSIDER_SESSION,
            "2222222222222222222222222222222222222222222222222222222222222222",
        )
        .await;
    let mut rng = XorShift64::new(0xDEAD_BEEF_5060_0001);

    // 1. Invalid room_id path parameters on both snapshot and submissions.
    for bad_room in [
        "Room_Bad",
        "1room_bad",
        "nounderscore",
        "room_",
        "room__bad",
        "room_-bad",
        "room_BAD",
    ] {
        for (method, path, payload) in [
            (
                Method::GET,
                format!("/api/v1/rooms/{bad_room}/snapshot"),
                None,
            ),
            (
                Method::POST,
                format!("/api/v1/rooms/{bad_room}/submissions"),
                Some(json!({
                    "prompt": "Check",
                    "idempotency_key": "valid-key-0001"
                })),
            ),
        ] {
            let (status, headers, body) =
                send_json(&owner_router, method, &path, payload, Some(&owner_cookie)).await;
            validate_rfc9457_problem(
                status,
                &headers,
                &body,
                ProblemClass::Validation,
                &[bad_room],
            );
            assert_eq!(body["errors"][0]["field"].as_str(), Some("room_id"));
            assert_eq!(
                body["instance"].as_str(),
                Some(if path.ends_with("/snapshot") {
                    "/api/v1/rooms/_/snapshot"
                } else {
                    "/api/v1/rooms/_/submissions"
                }),
                "invalid room_id must never be echoed into problem.instance"
            );
        }
    }

    // 2. Query parameters and wrong Content-Type fail closed with ValidationProblem.
    for (method, uri, content_type, expected_field) in [
        (
            Method::GET,
            "/api/v1/rooms/room_night_wire/snapshot?debug=1",
            None,
            "$query",
        ),
        (
            Method::POST,
            "/api/v1/rooms/room_night_wire/submissions?foo=bar",
            Some("application/json"),
            "$query",
        ),
        (
            Method::POST,
            "/api/v1/rooms/room_night_wire/submissions",
            Some("text/plain"),
            "$body",
        ),
    ] {
        let mut builder = Request::builder()
            .method(method.clone())
            .uri(uri)
            .header(HOST, SYNTHETIC_HOST)
            .header(COOKIE, &owner_cookie);
        if method != Method::GET {
            builder = builder.header(ORIGIN, SYNTHETIC_ORIGIN);
        }
        if let Some(ct) = content_type {
            builder = builder.header(CONTENT_TYPE, ct);
        }
        let body_bytes = if method == Method::POST {
            Body::from(r#"{"prompt":"x","idempotency_key":"valid-key-0002"}"#)
        } else {
            Body::empty()
        };
        let (status, headers, bytes) =
            send_raw(&owner_router, builder.body(body_bytes).expect("request")).await;
        let body: Value = serde_json::from_slice(&bytes).expect("problem JSON");
        validate_rfc9457_problem(status, &headers, &body, ProblemClass::Validation, &[]);
        assert_eq!(body["errors"][0]["field"].as_str(), Some(expected_field));
    }

    // 3. Prompt length boundary checks (0 and 4001 rejected; 1 and 4000 multibyte UTF-8 accepted).
    for bad_prompt in [String::new(), "é".repeat(4001), "a".repeat(4001)] {
        let (status, headers, body) = send_json(
            &owner_router,
            Method::POST,
            "/api/v1/rooms/room_night_wire/submissions",
            Some(json!({
                "prompt": bad_prompt,
                "idempotency_key": "prompt-bounds-001"
            })),
            Some(&owner_cookie),
        )
        .await;
        validate_rfc9457_problem(status, &headers, &body, ProblemClass::Validation, &[]);
        assert_eq!(body["errors"][0]["field"].as_str(), Some("prompt"));
    }

    // 1-character and 4000-character multi-byte UTF-8 prompts satisfy `minLength: 1` and `maxLength: 4000`.
    let min_utf8_prompt = "é".to_owned();
    assert_eq!(min_utf8_prompt.chars().count(), 1);
    let max_utf8_prompt = "é".repeat(4000);
    assert_eq!(max_utf8_prompt.chars().count(), 4000);
    assert!(max_utf8_prompt.len() > 4000);
    for (key, prompt) in [
        ("utf8-0001-prompt-ok", min_utf8_prompt),
        ("utf8-4000-prompt-ok", max_utf8_prompt),
    ] {
        let (status, headers, body) = send_json(
            &owner_router,
            Method::POST,
            "/api/v1/rooms/room_night_wire/submissions",
            Some(json!({
                "prompt": prompt,
                "idempotency_key": key
            })),
            Some(&owner_cookie),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "boundary prompt ({key}) must be accepted: {body}"
        );
        assert_cache_control_no_store(&headers);
        validate_submission_result_schema(&body);
        assert_eq!(body["status"].as_str(), Some("unsupported"));
    }

    // 4. Property-generated idempotency_key grammar validation (`^[A-Za-z0-9][A-Za-z0-9_.:-]{7,127}$`).
    let leading_ok = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let body_ok = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789_.:-";
    let bad_leading = b"_.:-";
    let bad_middle = b" /\\?#@!$%^&*()+={}[]|;,<>";

    for idx in 0..36 {
        let bad_key = match idx % 6 {
            0 => rng.pick_ascii(leading_ok, 7), // too short (minLength 8)
            1 => format!("a{}", rng.pick_ascii(body_ok, 128)), // too long (129 > maxLength 128)
            2 => format!(
                "{}{}",
                char::from(*rng.choose(bad_leading)),
                rng.pick_ascii(body_ok, 12)
            ),
            3 => format!(
                "k{}{}",
                rng.pick_ascii(body_ok, 4),
                rng.pick_ascii(bad_middle, 4)
            ),
            4 => String::new(),
            _ => format!("key_sentinel_{idx} with space"),
        };
        let (status, headers, body) = send_json(
            &owner_router,
            Method::POST,
            "/api/v1/rooms/room_night_wire/submissions",
            Some(json!({
                "prompt": "Unsupported scope prompt",
                "idempotency_key": bad_key
            })),
            Some(&owner_cookie),
        )
        .await;
        validate_rfc9457_problem(
            status,
            &headers,
            &body,
            ProblemClass::Validation,
            &[&bad_key],
        );
        assert_eq!(body["errors"][0]["field"].as_str(), Some("idempotency_key"));
    }

    // Valid boundary idempotency keys (exact length 8 and exact length 128) are accepted.
    for valid_key in [
        format!("A{}", rng.pick_ascii(body_ok, 7)),
        format!("9{}", rng.pick_ascii(body_ok, 127)),
    ] {
        let (status, headers, body) = send_json(
            &owner_router,
            Method::POST,
            "/api/v1/rooms/room_night_wire/submissions",
            Some(json!({
                "prompt": "Check boundary key",
                "idempotency_key": valid_key
            })),
            Some(&owner_cookie),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "valid key {valid_key} rejected: {body}"
        );
        assert_cache_control_no_store(&headers);
        validate_submission_result_schema(&body);
    }

    // 5. Property checks on JSON `expected_revision` literals.
    for invalid_literal in [
        "-1",
        "-1.0",
        "-18446744073709551616",
        "1.5",
        "0.0001",
        "1e-1",
        "null",
        "\"0\"",
        "true",
        "[]",
        "{}",
    ] {
        let raw = format!(
            r#"{{"prompt":"Check revision","idempotency_key":"rev-invalid-0001","expected_revision":{invalid_literal}}}"#
        );
        let request = Request::builder()
            .method(Method::POST)
            .uri("/api/v1/rooms/room_night_wire/submissions")
            .header(HOST, SYNTHETIC_HOST)
            .header(ORIGIN, SYNTHETIC_ORIGIN)
            .header(COOKIE, &owner_cookie)
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(raw))
            .expect("invalid revision request");
        let (status, headers, bytes) = send_raw(&owner_router, request).await;
        let body: Value = serde_json::from_slice(&bytes).expect("problem JSON");
        validate_rfc9457_problem(status, &headers, &body, ProblemClass::Validation, &[]);
        assert_eq!(
            body["errors"][0]["field"].as_str(),
            Some("expected_revision"),
            "literal={invalid_literal}"
        );
    }

    // Valid exact non-negative integer JSON literals (including huge > u64::MAX) parse cleanly
    // and report 409 `stale_revision` instead of overflowing or 500ing.
    for (idx, huge_or_stale_literal) in [
        "999999",
        "999999.0",
        "1e6",
        "18446744073709551615",
        "18446744073709551616",
        "1e100",
    ]
    .iter()
    .enumerate()
    {
        let raw = format!(
            r#"{{"prompt":"Check stale rev","idempotency_key":"rev-stale-{idx:04}","expected_revision":{huge_or_stale_literal}}}"#
        );
        let request = Request::builder()
            .method(Method::POST)
            .uri("/api/v1/rooms/room_night_wire/submissions")
            .header(HOST, SYNTHETIC_HOST)
            .header(ORIGIN, SYNTHETIC_ORIGIN)
            .header(COOKIE, &owner_cookie)
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(raw))
            .expect("stale revision request");
        let (status, headers, bytes) = send_raw(&owner_router, request).await;
        let body: Value = serde_json::from_slice(&bytes).expect("problem JSON");
        validate_rfc9457_problem(
            status,
            &headers,
            &body,
            ProblemClass::SubmissionConflict,
            &[],
        );
        assert_eq!(
            body["code"].as_str(),
            Some("stale_revision"),
            "literal={huge_or_stale_literal}"
        );
    }

    // 6. Unauthorized outsider principal fails closed on both submit (403) and snapshot (404) with zero private leak.
    let (status, headers, body) = send_json(
        &outsider_router,
        Method::POST,
        "/api/v1/rooms/room_night_wire/submissions",
        Some(json!({
            "prompt": NIGHT_WIRE_STARTER_PROMPT,
            "idempotency_key": "outsider-submit-001"
        })),
        Some(&outsider_cookie),
    )
    .await;
    validate_rfc9457_problem(
        status,
        &headers,
        &body,
        ProblemClass::Forbidden,
        &[PRIVATE_SECRET_ROOM_TITLE],
    );
    assert_eq!(body["code"].as_str(), Some("forbidden"));

    let (status, headers, body) = send_json(
        &outsider_router,
        Method::GET,
        "/api/v1/rooms/room_night_wire/snapshot",
        None,
        Some(&outsider_cookie),
    )
    .await;
    validate_rfc9457_problem(
        status,
        &headers,
        &body,
        ProblemClass::NotFound,
        &[PRIVATE_SECRET_ROOM_TITLE],
    );
    assert_eq!(body["code"].as_str(), Some("room_not_found"));
}

#[tokio::test]
async fn state_machine_preferences_and_submission_transitions_preserve_invariants() {
    let app = IsolatedContractApp::boot().await;
    let (owner_router, owner_cookie, _) =
        app.bootstrap_client(OWNER_SESSION, BOOTSTRAP_SECRET).await;
    let (outsider_router, outsider_cookie, _) = app
        .bootstrap_client(
            OUTSIDER_SESSION,
            "3333333333333333333333333333333333333333333333333333333333333333",
        )
        .await;

    // --- Part A: Preferences state machine ---
    // State 0: initial preferences are `none` with revision 0.
    let (status, headers, pref0) = send_json(
        &owner_router,
        Method::GET,
        "/api/v1/preferences",
        None,
        Some(&owner_cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_cache_control_no_store(&headers);
    validate_preferences_schema(&pref0);
    assert_eq!(pref0["last_selected_status"].as_str(), Some("none"));
    assert_eq!(pref0["revision"].as_i64(), Some(0));

    // Transition 0 -> 1: select room_night_wire with matching expected_revision = 0.
    let (status, headers, pref1) = send_json(
        &owner_router,
        Method::PUT,
        "/api/v1/preferences",
        Some(json!({
            "last_selected_room_id": SEED_ROOM_ID,
            "expected_revision": 0
        })),
        Some(&owner_cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_cache_control_no_store(&headers);
    validate_preferences_schema(&pref1);
    assert_eq!(pref1["last_selected_room_id"].as_str(), Some(SEED_ROOM_ID));
    assert_eq!(pref1["last_selected_status"].as_str(), Some("available"));
    assert_eq!(pref1["revision"].as_i64(), Some(1));

    // Rejected transition: stale expected_revision = 0 returns 409 StaleRevisionConflictProblem and preserves state.
    let (status, headers, stale_body) = send_json(
        &owner_router,
        Method::PUT,
        "/api/v1/preferences",
        Some(json!({
            "last_selected_room_id": SECONDARY_ROOM_ID,
            "expected_revision": 0
        })),
        Some(&owner_cookie),
    )
    .await;
    validate_rfc9457_problem(
        status,
        &headers,
        &stale_body,
        ProblemClass::StaleRevisionConflict,
        &[],
    );
    assert_eq!(stale_body["code"].as_str(), Some("stale_revision"));

    // Rejected transition: unknown room returns 404 NotFoundProblem; unauthorized room returns 403 ForbiddenProblem.
    let (status, headers, missing_body) = send_json(
        &owner_router,
        Method::PUT,
        "/api/v1/preferences",
        Some(json!({ "last_selected_room_id": "room_does_not_exist" })),
        Some(&owner_cookie),
    )
    .await;
    validate_rfc9457_problem(status, &headers, &missing_body, ProblemClass::NotFound, &[]);

    let (status, headers, forbidden_body) = send_json(
        &outsider_router,
        Method::PUT,
        "/api/v1/preferences",
        Some(json!({ "last_selected_room_id": SECONDARY_ROOM_ID })),
        Some(&outsider_cookie),
    )
    .await;
    validate_rfc9457_problem(
        status,
        &headers,
        &forbidden_body,
        ProblemClass::Forbidden,
        &[PRIVATE_SECRET_ROOM_TITLE],
    );

    let (collab_router, collab_cookie, _) = app
        .bootstrap_client(
            COLLABORATOR_SESSION,
            "4444444444444444444444444444444444444444444444444444444444444444",
        )
        .await;

    // Collaborator selects secondary room (authorized as member), then loses membership.
    let (status, headers, collab_pref1) = send_json(
        &collab_router,
        Method::PUT,
        "/api/v1/preferences",
        Some(json!({
            "last_selected_room_id": SECONDARY_ROOM_ID,
            "expected_revision": 0
        })),
        Some(&collab_cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_cache_control_no_store(&headers);
    validate_preferences_schema(&collab_pref1);
    assert_eq!(
        collab_pref1["last_selected_status"].as_str(),
        Some("available")
    );
    assert_eq!(collab_pref1["revision"].as_i64(), Some(1));

    // SQLite trigger invariant: room owner membership cannot be removed.
    let owner_delete =
        sqlx::query("DELETE FROM room_members WHERE room_id = ? AND principal_id = ?")
            .bind(SECONDARY_ROOM_ID)
            .bind(LOCAL_OWNER_PRINCIPAL_ID)
            .execute(&app.pool)
            .await;
    assert!(
        owner_delete.is_err(),
        "SQLite invariant must reject removing room owner membership"
    );

    // Revoking non-owner collaborator membership transitions read state to `unavailable`
    // with safe notice and zero private room title leak.
    sqlx::query("DELETE FROM room_members WHERE room_id = ? AND principal_id = ?")
        .bind(SECONDARY_ROOM_ID)
        .bind(COLLABORATOR_SESSION.principal_id)
        .execute(&app.pool)
        .await
        .expect("revoke collaborator secondary room membership");

    let (status, headers, pref_unavail) = send_json(
        &collab_router,
        Method::GET,
        "/api/v1/preferences",
        None,
        Some(&collab_cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_cache_control_no_store(&headers);
    validate_preferences_schema(&pref_unavail);
    assert_eq!(
        pref_unavail["last_selected_status"].as_str(),
        Some("unavailable")
    );
    assert_eq!(
        pref_unavail["last_selected_room_id"].as_str(),
        Some(SECONDARY_ROOM_ID)
    );
    assert!(
        !pref_unavail.to_string().contains(PRIVATE_SECRET_ROOM_TITLE),
        "unavailable preference notice must never leak private room metadata"
    );

    // Owner transition 1 -> 2 -> 3: select secondary room, then clear selection back to null (`none`).
    let (status, headers, pref2) = send_json(
        &owner_router,
        Method::PUT,
        "/api/v1/preferences",
        Some(json!({
            "last_selected_room_id": SECONDARY_ROOM_ID,
            "expected_revision": 1
        })),
        Some(&owner_cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_cache_control_no_store(&headers);
    validate_preferences_schema(&pref2);
    assert_eq!(
        pref2["last_selected_room_id"].as_str(),
        Some(SECONDARY_ROOM_ID)
    );
    assert_eq!(pref2["revision"].as_i64(), Some(2));

    let (status, headers, pref3) = send_json(
        &owner_router,
        Method::PUT,
        "/api/v1/preferences",
        Some(json!({
            "last_selected_room_id": null,
            "expected_revision": 2
        })),
        Some(&owner_cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_cache_control_no_store(&headers);
    validate_preferences_schema(&pref3);
    assert_eq!(pref3["last_selected_status"].as_str(), Some("none"));
    assert_eq!(pref3["revision"].as_i64(), Some(3));

    // --- Part B: Night Wire Submission & Snapshot state machine ---
    let (status, headers, initial_snap) = send_json(
        &owner_router,
        Method::GET,
        "/api/v1/rooms/room_night_wire/snapshot",
        None,
        Some(&owner_cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_cache_control_no_store(&headers);
    validate_room_snapshot_schema(&initial_snap);
    let rev0 = initial_snap["revision"].as_u64().expect("initial revision");
    let seq0 = initial_snap["watermark"]["event_seq"]
        .as_i64()
        .expect("initial watermark");

    // Step 1: Unsupported prompt returns honest scope explanation, zero dispatches/artifacts.
    let (status, headers, unsup1) = send_json(
        &owner_router,
        Method::POST,
        "/api/v1/rooms/room_night_wire/submissions",
        Some(json!({
            "prompt": "Predict crude oil futures for next year",
            "idempotency_key": "state-machine-unsup-001",
            "expected_revision": rev0
        })),
        Some(&owner_cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_cache_control_no_store(&headers);
    validate_submission_result_schema(&unsup1);
    assert_eq!(unsup1["status"].as_str(), Some("unsupported"));

    // Step 2: Identical idempotency_key replay returns exact original result.
    let (status, headers, unsup_replay) = send_json(
        &owner_router,
        Method::POST,
        "/api/v1/rooms/room_night_wire/submissions",
        Some(json!({
            "prompt": "Predict crude oil futures for next year",
            "idempotency_key": "state-machine-unsup-001",
            "expected_revision": rev0
        })),
        Some(&owner_cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_cache_control_no_store(&headers);
    assert_eq!(unsup_replay, unsup1);

    // Step 3: Conflicting reuse of same idempotency_key with different prompt fails 409 `conflicting_idempotency_key`.
    let (status, headers, conflict_body) = send_json(
        &owner_router,
        Method::POST,
        "/api/v1/rooms/room_night_wire/submissions",
        Some(json!({
            "prompt": NIGHT_WIRE_STARTER_PROMPT,
            "idempotency_key": "state-machine-unsup-001"
        })),
        Some(&owner_cookie),
    )
    .await;
    validate_rfc9457_problem(
        status,
        &headers,
        &conflict_body,
        ProblemClass::SubmissionConflict,
        &[],
    );
    assert_eq!(
        conflict_body["code"].as_str(),
        Some("conflicting_idempotency_key")
    );

    // Step 4: Canonical Night Wire prompt with current revision commits full filed submission.
    let current_rev = unsup1["revision"]
        .as_u64()
        .expect("post-unsupported revision");
    let (status, headers, filed) = send_json(
        &owner_router,
        Method::POST,
        "/api/v1/rooms/room_night_wire/submissions",
        Some(json!({
            "prompt": NIGHT_WIRE_STARTER_PROMPT,
            "idempotency_key": "state-machine-filed-002",
            "expected_revision": current_rev
        })),
        Some(&owner_cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "filed submission failed: {filed}");
    assert_cache_control_no_store(&headers);
    validate_submission_result_schema(&filed);
    assert_eq!(filed["status"].as_str(), Some("filed"));
    let rev_after = filed["revision"].as_u64().expect("filed revision");
    assert!(
        rev_after > current_rev,
        "filed submission must advance room revision ({current_rev} -> {rev_after})"
    );

    // Step 5: Stale expected_revision against the new room revision fails 409 `stale_revision` without overwriting.
    let (status, headers, stale_sub) = send_json(
        &owner_router,
        Method::POST,
        "/api/v1/rooms/room_night_wire/submissions",
        Some(json!({
            "prompt": NIGHT_WIRE_STARTER_PROMPT,
            "idempotency_key": "state-machine-stale-003",
            "expected_revision": current_rev
        })),
        Some(&owner_cookie),
    )
    .await;
    validate_rfc9457_problem(
        status,
        &headers,
        &stale_sub,
        ProblemClass::SubmissionConflict,
        &[],
    );
    assert_eq!(stale_sub["code"].as_str(), Some("stale_revision"));

    // Step 6: Authoritative RoomSnapshot reflects exact post-submission state, monotonic watermark & counts.
    let (status, headers, final_snap) = send_json(
        &owner_router,
        Method::GET,
        "/api/v1/rooms/room_night_wire/snapshot",
        None,
        Some(&owner_cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_cache_control_no_store(&headers);
    validate_room_snapshot_schema(&final_snap);
    assert_eq!(final_snap["revision"].as_u64(), Some(rev_after));
    let seq_after = final_snap["watermark"]["event_seq"]
        .as_i64()
        .expect("final watermark");
    assert!(
        seq_after > seq0,
        "snapshot watermark must strictly advance after filed submission ({seq0} -> {seq_after})"
    );
    assert!(
        final_snap["counts"]["dispatches"]
            .as_u64()
            .is_some_and(|n| n >= 1)
    );
    assert!(
        final_snap["counts"]["evidence_items"]
            .as_u64()
            .is_some_and(|n| n >= 1)
    );
    assert!(
        final_snap["counts"]["dissent_items"]
            .as_u64()
            .is_some_and(|n| n >= 1)
    );

    // Confirm durable SQLite preferences state matches the final HTTP response (`pref3`).
    let persisted = app
        .preferences
        .read(&PrincipalId::parse(LOCAL_OWNER_PRINCIPAL_ID).unwrap())
        .await
        .expect("persisted preferences readable");
    assert_eq!(persisted.revision(), 3);
    assert_eq!(persisted.last_selected_room_id(), None);
    assert_eq!(persisted.last_selected_status(), LastSelectedStatus::None);
}

#[test]
fn domain_invariants_property_suite() {
    let mut rng = XorShift64::new(0xD0A1_71CE_5060_9999);
    let lower = b"abcdefghijklmnopqrstuvwxyz";
    let id_body = b"abcdefghijklmnopqrstuvwxyz0123456789._-";
    let invalid_id_chars = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ /?!@#$%^&*()+=[]{};:,<>";

    // 1. Identifier grammar property checks across PrincipalId, RoomId, ResourceId, EventId, and Revision.
    let lower_alnum = b"abcdefghijklmnopqrstuvwxyz0123456789";
    for _ in 0..80 {
        let len = 1 + rng.range(24);
        let valid = format!(
            "{}{}",
            char::from(*rng.choose(lower)),
            rng.pick_ascii(id_body, len)
        );
        assert_eq!(
            PrincipalId::parse(&valid)
                .expect("valid PrincipalId")
                .as_str(),
            valid
        );
        assert_eq!(RoomId::parse(&valid).expect("valid RoomId").as_str(), valid);
        assert_eq!(
            ResourceId::parse(&valid)
                .expect("valid ResourceId")
                .as_str(),
            valid
        );

        let valid_evt = format!(
            "evt_{}{}",
            char::from(*rng.choose(lower_alnum)),
            rng.pick_ascii(id_body, len)
        );
        assert_eq!(
            EventId::parse(&valid_evt).expect("valid EventId").as_str(),
            valid_evt
        );
        if !valid.starts_with("evt_") {
            assert!(
                EventId::parse(&valid).is_err(),
                "EventId without evt_ prefix must fail: {valid:?}"
            );
        }

        let invalid = match rng.range(3) {
            0 => format!(
                "{}{}",
                rng.pick_ascii(b"0123456789._-A", 1),
                rng.pick_ascii(id_body, 8)
            ),
            1 => format!(
                "{}{}{}",
                char::from(*rng.choose(lower)),
                rng.pick_ascii(id_body, 3),
                char::from(*rng.choose(invalid_id_chars))
            ),
            _ => String::new(),
        };
        assert!(
            PrincipalId::parse(&invalid).is_err(),
            "accepted bad PrincipalId {invalid:?}"
        );
        assert!(
            RoomId::parse(&invalid).is_err(),
            "accepted bad RoomId {invalid:?}"
        );
        assert!(
            ResourceId::parse(&invalid).is_err(),
            "accepted bad ResourceId {invalid:?}"
        );
        assert!(
            EventId::parse(&invalid).is_err(),
            "accepted bad EventId {invalid:?}"
        );
    }

    // Revision bounds: 0..=i64::MAX valid; > i64::MAX and negative i64 rejected; checked_next overflows cleanly.
    assert_eq!(Revision::zero().get(), 0);
    assert_eq!(Revision::new(i64::MAX as u64).unwrap().as_i64(), i64::MAX);
    assert!(Revision::new(i64::MAX as u64 + 1).is_err());
    assert!(Revision::from_i64(-1).is_err());
    assert!(
        Revision::new(i64::MAX as u64)
            .unwrap()
            .checked_next()
            .is_err()
    );

    // 2. IdempotencyKey bounds (8..=128 ASCII starting with alphanumeric).
    let leading_alnum = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    for _ in 0..40 {
        let tail_len = 7 + rng.range(40);
        let valid_key = format!(
            "{}{}",
            char::from(*rng.choose(leading_alnum)),
            rng.pick_ascii(
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789_.:-",
                tail_len,
            )
        );
        assert_eq!(
            IdempotencyKey::parse(&valid_key)
                .expect("valid idempotency key")
                .as_str(),
            valid_key
        );
    }
    assert!(IdempotencyKey::parse("").is_err());
    assert!(IdempotencyKey::parse("   ").is_err());
    assert!(IdempotencyKey::parse("a".repeat(129)).is_err());

    // 3. Principal & Room ownership invariants.
    for blank in ["", " ", "\t\n\r", "\u{000B} "] {
        let id = PrincipalId::parse("prn_blank_check").unwrap();
        assert_eq!(
            Principal::new(id, PrincipalKind::Human, blank),
            Err(PrincipalError::EmptyDisplayName)
        );
    }

    let actions = [
        AccessAction::Read,
        AccessAction::Mutate,
        AccessAction::Snapshot,
        AccessAction::EventHistory,
    ];
    let mut verified_cases: BTreeMap<&'static str, usize> = BTreeMap::new();

    for case in 0..50 {
        let owner = Principal::new(
            PrincipalId::parse(format!("prn_owner_{case}")).unwrap(),
            PrincipalKind::Human,
            format!("Owner {case}"),
        )
        .unwrap();
        let member_human = Principal::new(
            PrincipalId::parse(format!("prn_member_{case}")).unwrap(),
            PrincipalKind::Human,
            format!("Member {case}"),
        )
        .unwrap();
        let member_bot = Principal::new(
            PrincipalId::parse(format!("prn_bot_{case}")).unwrap(),
            PrincipalKind::Bot,
            format!("Bot {case}"),
        )
        .unwrap();
        let outsider = Principal::new(
            PrincipalId::parse(format!("prn_outsider_{case}")).unwrap(),
            PrincipalKind::Human,
            format!("Outsider {case}"),
        )
        .unwrap();

        assert!(owner.is_human() && !owner.is_bot());
        assert!(member_bot.is_bot() && !member_bot.is_human());

        let room_id = RoomId::parse(format!("room_prop_{case}")).unwrap();
        let other_room_id = RoomId::parse(format!("room_other_{case}")).unwrap();

        // Bots can never own rooms.
        assert_eq!(
            Room::new(room_id.clone(), &member_bot, vec![]),
            Err(RoomError::BotOwnerNotAllowed)
        );

        // Room always includes owner, deduplicates, and sorts members deterministically.
        let room = Room::new(
            room_id.clone(),
            &owner,
            vec![
                member_bot.id().clone(),
                member_human.id().clone(),
                member_bot.id().clone(),
            ],
        )
        .expect("human-owned room");
        assert!(room.has_member(owner.id()));
        assert!(room.has_member(member_human.id()));
        assert!(room.has_member(member_bot.id()));
        assert!(!room.has_member(outsider.id()));
        assert_eq!(room.members().len(), 3);
        assert!(room.members().windows(2).all(|pair| pair[0] < pair[1]));

        let other_room = Room::new(other_room_id.clone(), &outsider, vec![]).unwrap();
        let room_resource = Resource::new(
            ResourceId::parse(format!("res_room_{case}")).unwrap(),
            ResourceScope::Room {
                room_id: room_id.clone(),
            },
        );
        let owner_private = Resource::new(
            ResourceId::parse(format!("res_priv_owner_{case}")).unwrap(),
            ResourceScope::Private {
                owner: owner.id().clone(),
            },
        );
        let bot_private = Resource::new(
            ResourceId::parse(format!("res_priv_bot_{case}")).unwrap(),
            ResourceScope::Private {
                owner: member_bot.id().clone(),
            },
        );

        for action in actions {
            assert!(authorize_room(&owner, &room, action).is_ok());
            assert!(authorize_room(&member_human, &room, action).is_ok());
            assert!(authorize_room(&member_bot, &room, action).is_ok());
            assert_eq!(
                authorize_room(&outsider, &room, action),
                Err(AuthorizationError::RoomScopeDenied {
                    principal: outsider.id().clone(),
                })
            );

            // Room-scoped resource requires matching room AND membership.
            assert!(
                authorize_resource_in_room(&member_human, &room_resource, Some(&room), action)
                    .is_ok()
            );
            assert_eq!(
                authorize_resource_in_room(&member_human, &room_resource, None, action),
                Err(AuthorizationError::RoomScopeDenied {
                    principal: member_human.id().clone(),
                })
            );
            assert_eq!(
                authorize_resource_in_room(&owner, &room_resource, Some(&other_room), action),
                Err(AuthorizationError::RoomScopeDenied {
                    principal: owner.id().clone(),
                })
            );
            assert_eq!(
                authorize_resource_in_room(&outsider, &room_resource, Some(&room), action),
                Err(AuthorizationError::RoomScopeDenied {
                    principal: outsider.id().clone(),
                })
            );

            // Private resources: owner allowed (except bots cannot Mutate), non-owners denied.
            assert!(authorize_resource_in_room(&owner, &owner_private, None, action).is_ok());
            assert_eq!(
                authorize_resource_in_room(&outsider, &owner_private, Some(&room), action),
                Err(AuthorizationError::PrivateResourceDenied {
                    principal: outsider.id().clone(),
                })
            );
            if action == AccessAction::Mutate {
                assert_eq!(
                    authorize_resource_in_room(&member_bot, &bot_private, None, action),
                    Err(AuthorizationError::BotMutationDenied {
                        principal: member_bot.id().clone(),
                    })
                );
                *verified_cases.entry("bot_mutate_denied").or_default() += 1;
            } else {
                assert!(
                    authorize_resource_in_room(&member_bot, &bot_private, None, action).is_ok()
                );
                *verified_cases.entry("bot_non_mutate_allowed").or_default() += 1;
            }
        }

        // Snapshot read handle preserves exact principal and resource bindings on authorization.
        let snap =
            read_snapshot(&member_human, &room_resource, Some(&room)).expect("authorized snapshot");
        assert_eq!(snap.principal(), member_human.id());
        assert_eq!(snap.resource(), &room_resource);
        assert!(read_snapshot(&outsider, &room_resource, Some(&room)).is_err());
    }
    assert_eq!(verified_cases.get("bot_mutate_denied"), Some(&50));
    assert_eq!(verified_cases.get("bot_non_mutate_allowed"), Some(&150));
}

fn assert_disjoint_from_env_home(temp_home: &Path) {
    let canonical_temp = fs::canonicalize(temp_home).expect("canonical temp home");
    let default_home = env_home();
    let comparable_default = fs::canonicalize(&default_home).unwrap_or_else(|_| {
        if let (Some(parent), Some(name)) = (default_home.parent(), default_home.file_name()) {
            if let Ok(canon_parent) = fs::canonicalize(parent) {
                return canon_parent.join(name);
            }
        }
        default_home.clone()
    });
    assert!(
        canonical_temp != comparable_default
            && !canonical_temp.starts_with(&comparable_default)
            && !comparable_default.starts_with(&canonical_temp),
        "isolated test home must be disjoint from TERMINALQ_HOME / ~/.terminalq-standalone"
    );
}

fn create_unique_private_temp_dir() -> PathBuf {
    let base = std::env::temp_dir();
    let pid = std::process::id();
    for _ in 0..64 {
        let mut bytes = [0_u8; 16];
        getrandom::getrandom(&mut bytes).expect("random temp dir nonce");
        const DIGITS: &[u8; 16] = b"0123456789abcdef";
        let mut hex = String::with_capacity(32);
        for byte in bytes {
            hex.push(char::from(DIGITS[usize::from(byte >> 4)]));
            hex.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
        }
        let candidate = base.join(format!("terminalq-contract-prop-{pid}-{hex}"));
        let created = {
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                let mut builder = fs::DirBuilder::new();
                builder.mode(0o700);
                builder.create(&candidate)
            }
            #[cfg(not(unix))]
            {
                fs::create_dir(&candidate)
            }
        };
        match created {
            Ok(()) => return candidate,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => panic!("failed to create unique private temp dir: {error}"),
        }
    }
    panic!("could not allocate unique temp dir after 64 attempts");
}

fn create_private_dir(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder.create(path).expect("create private dir");
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).expect("chmod 0700");
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(path).expect("create dir");
    }
}

fn write_private_file(path: &Path, contents: &str) {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).expect("create private file");
    file.write_all(contents.as_bytes())
        .expect("write private file");
    file.flush().expect("flush private file");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).expect("chmod 0600");
    }
}
