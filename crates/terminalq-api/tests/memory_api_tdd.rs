//! Authenticated HTTP and visibility-safe citation projection TDD tests for
//! `/api/v1/memories*`, `/api/v1/memories/suggestions*` and Brief/Contribution/
//! EvidenceItem snapshot projections (`terminalq-04-memory-services:T408`).

#![forbid(unsafe_code)]

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::header::{
    CACHE_CONTROL, CONTENT_TYPE, COOKIE, HOST, ORIGIN, SET_COOKIE, X_CONTENT_TYPE_OPTIONS,
};
use axum::http::{Method, Request, StatusCode};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use terminalq_api::auth::{AuthState, SessionPrincipal};
use terminalq_api::config::Mode;
use terminalq_api::memory_routes::{
    MemoryRoutesState, project_brief_snapshot_citations, project_contribution_citations,
    project_evidence_item_citation, router as memory_router,
};
use terminalq_api::routes;
use terminalq_domain::bot::BotId;
use terminalq_domain::bot_run::BotRunId;
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::ids::Revision;
use terminalq_domain::memory::{
    MemoryScope, RESTRICTED_CITATION_LABEL, RESTRICTED_CITATION_REASON,
};
use terminalq_domain::policy::{
    BotActionAttribution, CallerIdentity, CallerResolutionInput, OperationKind, PolicyMode,
    PolicyService, PrincipalRole, ProtectedSurface, ResolvedCaller,
};
use terminalq_domain::room::{ResourceId, RoomId};
use terminalq_store::memory_store::{
    DELETED_CITATION_LABEL, DELETED_CITATION_REASON, MemoryStore, ProposeSuggestionRequest,
};
use terminalq_store::startup;
use tower::ServiceExt;

const SECRET_OWNER: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SECRET_MEMBER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const SECRET_OUTSIDER: &str = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";
const SECRET_BOT: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
const LOOPBACK_HOST: &str = "127.0.0.1:7313";
const LOOPBACK_ORIGIN: &str = "http://127.0.0.1:7313";
const T0: &str = "2026-01-15T14:00:00Z";
const T0_MS: u64 = 1_768_485_600_000;
const T_FUTURE: &str = "2026-06-01T00:00:00Z";

static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

struct MemoryApiHarness {
    owner_app: Router,
    member_app: Router,
    outsider_app: Router,
    bot_app: Router,
    store: MemoryStore,
    owner_cookie: String,
    member_cookie: String,
    outsider_cookie: String,
    bot_cookie: String,
    root: PathBuf,
}

impl Drop for MemoryApiHarness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn owner_principal() -> SessionPrincipal {
    SessionPrincipal {
        principal_id: "prn_owner_human",
        kind: "human",
        display_name: "Demo Owner",
        role: "owner",
        owner_principal_id: None,
    }
}

fn member_principal() -> SessionPrincipal {
    SessionPrincipal {
        principal_id: "prn_member_human",
        kind: "human",
        display_name: "Room Member",
        role: "member",
        owner_principal_id: None,
    }
}

fn outsider_principal() -> SessionPrincipal {
    SessionPrincipal {
        principal_id: "prn_outsider_human",
        kind: "human",
        display_name: "Outsider Reader",
        role: "reader",
        owner_principal_id: None,
    }
}

fn bot_principal() -> SessionPrincipal {
    SessionPrincipal {
        principal_id: "bot_desk_wire",
        kind: "bot",
        display_name: "Desk Wire",
        role: "member",
        owner_principal_id: Some("prn_owner_human"),
    }
}

async fn bootstrap_cookie(auth: &AuthState, secret: &str) -> String {
    let app = routes::router(auth.clone());
    let req = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/session/bootstrap")
        .header(HOST, LOOPBACK_HOST)
        .header(ORIGIN, LOOPBACK_ORIGIN)
        .header(CONTENT_TYPE, "application/json")
        .body(Body::from(json!({ "secret": secret }).to_string()))
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let set_cookie = resp
        .headers()
        .get(SET_COOKIE)
        .expect("bootstrap must issue tq_session cookie")
        .to_str()
        .unwrap();
    set_cookie.split(';').next().unwrap().to_owned()
}

async fn boot_harness(label: &str) -> MemoryApiHarness {
    let seq = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "terminalq-api-memory-{label}-{}-{seq}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("create temp dir");
    let db_path = root.join("store.sqlite3");
    let pool = startup::open_local(&db_path, false)
        .await
        .expect("init store");

    for (id, kind, name) in [
        ("prn_owner_human", "human", "Demo Owner"),
        ("prn_member_human", "human", "Room Member"),
        ("prn_outsider_human", "human", "Outsider Reader"),
        ("bot_desk_wire", "bot", "Desk Wire"),
    ] {
        sqlx::query(
            "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at) VALUES (?, ?, ?, ?)",
        )
        .bind(id)
        .bind(kind)
        .bind(name)
        .bind(T0)
        .execute(&pool)
        .await
        .expect("seed principal");
    }

    sqlx::query(
        "INSERT INTO rooms (id, owner_principal_id, title, created_at)
         VALUES ('room_night_wire', 'prn_owner_human', 'Night Wire', ?)",
    )
    .bind(T0)
    .execute(&pool)
    .await
    .expect("seed room");
    sqlx::query(
        "INSERT OR IGNORE INTO room_members (room_id, principal_id, role)
         VALUES ('room_night_wire', 'prn_owner_human', 'owner'),
                ('room_night_wire', 'prn_member_human', 'member'),
                ('room_night_wire', 'bot_desk_wire', 'member')",
    )
    .execute(&pool)
    .await
    .expect("seed members");
    sqlx::query(
        "UPDATE room_privacy_policies
         SET memory_capture_mode = 'suggest_only',
             memory_recall_enabled = 1,
             updated_by_principal_id = 'prn_owner_human',
             updated_at = ?
         WHERE room_id = 'room_night_wire'",
    )
    .bind(T0)
    .execute(&pool)
    .await
    .expect("seed room privacy policy");

    let initial_dt = DateTime::parse_from_rfc3339(T0)
        .unwrap()
        .with_timezone(&Utc);
    let clock_epoch = Arc::new(AtomicI64::new(initial_dt.timestamp()));
    let store = MemoryStore::new(pool.clone(), PolicyMode::Synthetic);

    let owner_auth = AuthState::from_bootstrap_secret_for_principal(
        SECRET_OWNER,
        Mode::Synthetic,
        owner_principal(),
    );
    let member_auth = AuthState::from_bootstrap_secret_for_principal(
        SECRET_MEMBER,
        Mode::Synthetic,
        member_principal(),
    );
    let outsider_auth = AuthState::from_bootstrap_secret_for_principal(
        SECRET_OUTSIDER,
        Mode::Synthetic,
        outsider_principal(),
    );
    let bot_auth = AuthState::from_bootstrap_secret_for_principal(
        SECRET_BOT,
        Mode::Synthetic,
        bot_principal(),
    );

    let owner_cookie = bootstrap_cookie(&owner_auth, SECRET_OWNER).await;
    let member_cookie = bootstrap_cookie(&member_auth, SECRET_MEMBER).await;
    let outsider_cookie = bootstrap_cookie(&outsider_auth, SECRET_OUTSIDER).await;
    let bot_cookie = bootstrap_cookie(&bot_auth, SECRET_BOT).await;

    let make_app = |auth: AuthState, store: MemoryStore, clock: Arc<AtomicI64>| {
        let state = MemoryRoutesState::new(auth, store).with_clock(move || {
            DateTime::<Utc>::from_timestamp(clock.load(Ordering::SeqCst), 0).unwrap()
        });
        memory_router(state)
    };

    let owner_app = make_app(owner_auth, store.clone(), Arc::clone(&clock_epoch));
    let member_app = make_app(member_auth, store.clone(), Arc::clone(&clock_epoch));
    let outsider_app = make_app(outsider_auth, store.clone(), Arc::clone(&clock_epoch));
    let bot_app = make_app(bot_auth, store.clone(), Arc::clone(&clock_epoch));

    MemoryApiHarness {
        owner_app,
        member_app,
        outsider_app,
        bot_app,
        store,
        owner_cookie,
        member_cookie,
        outsider_cookie,
        bot_cookie,
        root,
    }
}

#[allow(clippy::too_many_arguments)]
async fn send_raw(
    app: &Router,
    method: Method,
    uri: &str,
    cookie: Option<&str>,
    host: Option<&str>,
    origin: Option<&str>,
    extra_header: Option<(&str, &str)>,
    body: Option<String>,
) -> (StatusCode, axum::http::HeaderMap, Value) {
    let mut builder = Request::builder().method(method.clone()).uri(uri);
    if let Some(h) = host {
        builder = builder.header(HOST, h);
    }
    if let Some(o) = origin {
        builder = builder.header(ORIGIN, o);
    }
    if let Some(c) = cookie {
        builder = builder.header(COOKIE, c);
    }
    if let Some((k, v)) = extra_header {
        builder = builder.header(k, v);
    }
    let req = if let Some(raw) = body {
        builder
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(raw))
            .unwrap()
    } else {
        builder.body(Body::empty()).unwrap()
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = to_bytes(resp.into_body(), 2 * 1024 * 1024).await.unwrap();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, headers, json)
}

fn assert_no_store_headers(headers: &axum::http::HeaderMap) {
    assert_eq!(
        headers.get(CACHE_CONTROL).and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    assert_eq!(
        headers
            .get(X_CONTENT_TYPE_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    assert!(headers.get(SET_COOKIE).is_none());
}

fn resolve_human(id: &str, name: &str, role: PrincipalRole) -> ResolvedCaller {
    let policy = PolicyService::new(PolicyMode::Synthetic);
    let principal =
        Principal::new(PrincipalId::parse(id).unwrap(), PrincipalKind::Human, name).unwrap();
    let identity =
        CallerIdentity::authenticated_human(principal, format!("ses_{id}"), role).unwrap();
    policy
        .resolve_caller(CallerResolutionInput {
            authenticated_session: Some(identity),
            client_supplied_principal_ids: &[],
            surface: ProtectedSurface::Rest,
            operation: OperationKind::Read,
            policy_revision: Revision::new(1).unwrap(),
            timestamp_epoch_ms: T0_MS,
        })
        .unwrap()
        .0
}

fn resolve_bot(bot_id: &str, owner_id: &str, room_id: &str, run_id: &str) -> ResolvedCaller {
    let policy = PolicyService::new(PolicyMode::Synthetic);
    let bot_p = Principal::new(
        PrincipalId::parse(bot_id).unwrap(),
        PrincipalKind::Bot,
        "Desk Wire",
    )
    .unwrap();
    let owner_p = Principal::new(
        PrincipalId::parse(owner_id).unwrap(),
        PrincipalKind::Human,
        "Demo Owner",
    )
    .unwrap();
    let attr = BotActionAttribution::new(
        bot_p,
        BotId::parse(bot_id).unwrap(),
        owner_p,
        format!("ses_{owner_id}"),
        PrincipalRole::Owner,
        RoomId::parse(room_id).unwrap(),
        BotRunId::parse(run_id).unwrap(),
    )
    .unwrap();
    policy
        .resolve_caller(CallerResolutionInput {
            authenticated_session: Some(CallerIdentity::Bot(attr)),
            client_supplied_principal_ids: &[],
            surface: ProtectedSurface::Rest,
            operation: OperationKind::Write,
            policy_revision: Revision::new(1).unwrap(),
            timestamp_epoch_ms: T0_MS,
        })
        .unwrap()
        .0
}

#[tokio::test]
async fn enforces_cookie_auth_loopback_host_origin_no_store_and_duplicate_json_key_400() {
    let h = boot_harness("security_guards").await;

    // 1. Missing session cookie -> 401 Unauthorized + no-store.
    let (status, headers, body) = send_raw(
        &h.owner_app,
        Method::GET,
        "/api/v1/memories",
        None,
        Some(LOOPBACK_HOST),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_no_store_headers(&headers);
    assert_eq!(body["code"], "unauthorized");

    // 2. Non-loopback Host -> 403 forbidden_host.
    let (status, headers, body) = send_raw(
        &h.owner_app,
        Method::GET,
        "/api/v1/memories",
        Some(&h.owner_cookie),
        Some("evil.example.test:7313"),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_no_store_headers(&headers);
    assert_eq!(body["code"], "forbidden_host");

    // 3. Missing Origin on state-changing POST -> 403 forbidden_origin.
    let (status, headers, body) = send_raw(
        &h.owner_app,
        Method::POST,
        "/api/v1/memories",
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        None,
        None,
        Some(
            json!({
                "subject": "Rule",
                "content": "Hold cash",
                "scope": "user_private"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_no_store_headers(&headers);
    assert_eq!(body["code"], "forbidden_origin");

    // 4. Spoofed X-User-Id header -> 403 forbidden.
    let (status, headers, body) = send_raw(
        &h.owner_app,
        Method::GET,
        "/api/v1/memories",
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        None,
        Some(("x-user-id", "prn_member_human")),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_no_store_headers(&headers);
    assert_eq!(body["code"], "forbidden");

    // 5. Duplicate JSON keys MUST return HTTP 400 (NEVER 422).
    let dup_payload =
        r#"{"subject":"First","subject":"Second","content":"Body","scope":"user_private"}"#;
    let (status, headers, body) = send_raw(
        &h.owner_app,
        Method::POST,
        "/api/v1/memories",
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        None,
        Some(dup_payload.to_owned()),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_ne!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_no_store_headers(&headers);
    assert_eq!(body["code"], "validation_error");
    assert_eq!(body["errors"][0]["code"], "duplicate_key");

    // 6. Unknown JSON property MUST return HTTP 400 (NEVER 422).
    let (status, headers, _) = send_raw(
        &h.owner_app,
        Method::POST,
        "/api/v1/memories",
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        None,
        Some(
            json!({
                "subject": "Rule",
                "content": "Body",
                "scope": "user_private",
                "unexpected_extra": true
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_no_store_headers(&headers);
}

#[tokio::test]
async fn memory_crud_fts5_search_correction_exclusion_forgetting_and_conflicts() {
    let h = boot_harness("memory_crud").await;

    // 1. Create private memory with idempotency key.
    let create_payload = json!({
        "subject": "Single-name concentration cap",
        "content": "Keep synthetic concentration at or below 12 percent.",
        "scope": "user_private",
        "origin_evidence_ref": "evd_filing_001",
        "confidence": 1.0,
        "idempotency_key": "idem_mem_create_001"
    });
    let (status, headers, created) = send_raw(
        &h.owner_app,
        Method::POST,
        "/api/v1/memories",
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        None,
        Some(create_payload.to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_no_store_headers(&headers);
    let mem_id = created["memory_id"].as_str().unwrap().to_owned();
    assert_eq!(created["scope"], "user_private");
    assert_eq!(created["visibility"], "owner_private");
    assert_eq!(created["confirmation_status"], "confirmed");
    assert_eq!(created["version"], 1);
    assert_eq!(created["revision"], 1);

    // Exact idempotency replay returns same memory_id.
    let (status, _, replayed) = send_raw(
        &h.owner_app,
        Method::POST,
        "/api/v1/memories",
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        None,
        Some(create_payload.to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(replayed["memory_id"], mem_id);

    // Conflicting idempotency key returns 409 PrivacyConflictProblem.
    let (status, headers, conflict) = send_raw(
        &h.owner_app,
        Method::POST,
        "/api/v1/memories",
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        None,
        Some(
            json!({
                "subject": "Different subject",
                "content": "Different content",
                "scope": "user_private",
                "idempotency_key": "idem_mem_create_001"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_no_store_headers(&headers);
    assert_eq!(conflict["code"], "conflicting_idempotency_key");

    // 2. Member cannot GET or search Owner's private memory.
    let (status, _, forbidden_body) = send_raw(
        &h.member_app,
        Method::GET,
        &format!("/api/v1/memories/{mem_id}"),
        Some(&h.member_cookie),
        Some(LOOPBACK_HOST),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(!forbidden_body.to_string().contains("concentration"));

    let (status, _, member_search) = send_raw(
        &h.member_app,
        Method::GET,
        "/api/v1/memories?q=concentration",
        Some(&h.member_cookie),
        Some(LOOPBACK_HOST),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(member_search["total"], 0);
    assert_eq!(member_search["items"].as_array().unwrap().len(), 0);

    // 3. Bot cannot POST confirmed memory or PATCH private memory.
    let (status, _, _) = send_raw(
        &h.bot_app,
        Method::POST,
        "/api/v1/memories",
        Some(&h.bot_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        None,
        Some(
            json!({
                "subject": "Bot attempt",
                "content": "Bot tries confirmed save",
                "scope": "user_private"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, _, _) = send_raw(
        &h.bot_app,
        Method::PATCH,
        &format!("/api/v1/memories/{mem_id}"),
        Some(&h.bot_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        None,
        Some(
            json!({
                "expected_revision": 1,
                "scope": "room_shared",
                "room_id": "room_night_wire"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // 4. Owner excludes from recall via PATCH, then re-enables; stale revision -> 409.
    let (status, _, excluded) = send_raw(
        &h.owner_app,
        Method::PATCH,
        &format!("/api/v1/memories/{mem_id}"),
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        None,
        Some(
            json!({
                "expected_revision": 1,
                "excluded_from_recall": true
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(excluded["excluded_from_recall"], true);
    assert_eq!(excluded["status"], "excluded");
    assert_eq!(excluded["revision"], 2);

    // Excluded memory is hidden from default search, visible when include_excluded=true.
    let (status, _, default_search) = send_raw(
        &h.owner_app,
        Method::GET,
        "/api/v1/memories?q=concentration",
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(default_search["total"], 0);

    let (status, _, inspected) = send_raw(
        &h.owner_app,
        Method::GET,
        "/api/v1/memories?q=concentration&include_excluded=true",
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(inspected["total"], 1);

    // Stale expected_revision=1 fails with 409 stale_revision.
    let (status, _, stale) = send_raw(
        &h.owner_app,
        Method::PATCH,
        &format!("/api/v1/memories/{mem_id}"),
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        None,
        Some(
            json!({
                "expected_revision": 1,
                "excluded_from_recall": false
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(stale["code"], "stale_revision");

    // Re-enable with expected_revision=2.
    let (status, _, active_again) = send_raw(
        &h.owner_app,
        Method::PATCH,
        &format!("/api/v1/memories/{mem_id}"),
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        None,
        Some(
            json!({
                "expected_revision": 2,
                "excluded_from_recall": false
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(active_again["status"], "active");
    assert_eq!(active_again["revision"], 3);

    // 5. Non-destructive correction creates version 2 and supersedes version 1.
    let (status, headers, corrected) = send_raw(
        &h.owner_app,
        Method::POST,
        &format!("/api/v1/memories/{mem_id}/correct"),
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        None,
        Some(
            json!({
                "expected_revision": 3,
                "corrected_content": "Maintain single-name synthetic exposure at or below 10 percent.",
                "reason": "Tightened mandate limit"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_no_store_headers(&headers);
    let v2_id = corrected["current_memory"]["memory_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(corrected["current_memory"]["version"], 2);
    assert_eq!(corrected["current_memory"]["supersedes_memory_id"], mem_id);
    assert_eq!(corrected["superseded_memory"]["status"], "superseded");
    assert_eq!(
        corrected["superseded_memory"]["superseded_by_memory_id"],
        v2_id
    );

    // Default FTS5 search returns only version 2; include_superseded=true returns both.
    let (status, _, active_only) = send_raw(
        &h.owner_app,
        Method::GET,
        "/api/v1/memories?q=concentration",
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(active_only["total"], 1);
    assert_eq!(active_only["items"][0]["memory_id"], v2_id);

    let (status, _, with_lineage) = send_raw(
        &h.owner_app,
        Method::GET,
        "/api/v1/memories?q=concentration&include_superseded=true",
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(with_lineage["total"], 2);

    // 6. DELETE /api/v1/memories/{v2_id} forgets immediately with 7-surface receipt.
    let (status, headers, forgotten) = send_raw(
        &h.owner_app,
        Method::DELETE,
        &format!("/api/v1/memories/{v2_id}?expected_revision=1"),
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_no_store_headers(&headers);
    assert_eq!(forgotten["memory_id"], v2_id);
    assert_eq!(forgotten["immediately_unavailable"], true);
    assert_eq!(forgotten["conversation_history_unaffected"], true);
    assert_eq!(forgotten["surfaces"].as_array().unwrap().len(), 7);

    // Subsequent GET returns 404 without leaking content; FTS5 search returns 0 active hits.
    let (status, _, gone) = send_raw(
        &h.owner_app,
        Method::GET,
        &format!("/api/v1/memories/{v2_id}"),
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(!gone.to_string().contains("10 percent"));

    let (status, _, post_delete_search) = send_raw(
        &h.owner_app,
        Method::GET,
        "/api/v1/memories?q=concentration",
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(post_delete_search["total"], 0);
}

#[tokio::test]
async fn memory_suggestions_endpoints_enforce_owner_consent_and_openapi_shape() {
    let h = boot_harness("suggestions_api").await;
    let bot = resolve_bot(
        "bot_desk_wire",
        "prn_owner_human",
        "room_night_wire",
        "run_sug_api",
    );

    let s1 = h
        .store
        .propose_suggestion(
            &bot,
            ProposeSuggestionRequest {
                suggestion_id: Some("sug_api_01".to_owned()),
                owner_principal_id: PrincipalId::parse("prn_owner_human").unwrap(),
                proposing_bot_display_name: "Desk Wire".to_owned(),
                origin_evidence_ref: ResourceId::parse("ctb_101").unwrap(),
                proposed_subject: "Briefing dissent placement".to_owned(),
                proposed_content: "Place dissenting risk views directly beneath the lede."
                    .to_owned(),
                proposed_scope: MemoryScope::RoomShared,
                proposed_room_id: Some(RoomId::parse("room_night_wire").unwrap()),
                proposed_bot_id: None,
                confidence: 0.9,
                expires_at: Some(T_FUTURE.to_owned()),
                now: T0.to_owned(),
                timestamp_epoch_ms: T0_MS,
            },
        )
        .await
        .expect("seed s1");
    assert_eq!(s1.suggestion_id, "sug_api_01");

    let _s2 = h
        .store
        .propose_suggestion(
            &bot,
            ProposeSuggestionRequest {
                suggestion_id: Some("sug_api_02".to_owned()),
                owner_principal_id: PrincipalId::parse("prn_owner_human").unwrap(),
                proposing_bot_display_name: "Desk Wire".to_owned(),
                origin_evidence_ref: ResourceId::parse("ctb_102").unwrap(),
                proposed_subject: "Dismissable suggestion".to_owned(),
                proposed_content: "Optional stylistic note.".to_owned(),
                proposed_scope: MemoryScope::UserPrivate,
                proposed_room_id: None,
                proposed_bot_id: None,
                confidence: 0.6,
                expires_at: None,
                now: T0.to_owned(),
                timestamp_epoch_ms: T0_MS,
            },
        )
        .await
        .expect("seed s2");

    // GET /api/v1/memories/suggestions routes cleanly (not shadowed by /{memory_id}).
    let (status, headers, list) = send_raw(
        &h.owner_app,
        Method::GET,
        "/api/v1/memories/suggestions?status=pending",
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_no_store_headers(&headers);
    assert_eq!(list["pending_count"], 2);
    assert_eq!(list["total"], 2);

    // Member sees 0 of Owner's suggestions; bot gets 403.
    let (status, _, member_list) = send_raw(
        &h.member_app,
        Method::GET,
        "/api/v1/memories/suggestions",
        Some(&h.member_cookie),
        Some(LOOPBACK_HOST),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(member_list["total"], 0);

    let (status, _, _) = send_raw(
        &h.bot_app,
        Method::POST,
        "/api/v1/memories/suggestions/sug_api_01/decide",
        Some(&h.bot_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        None,
        Some(
            json!({
                "decision": "accept",
                "expected_revision": 1
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Owner accepts sug_api_01.
    let (status, headers, accepted) = send_raw(
        &h.owner_app,
        Method::POST,
        "/api/v1/memories/suggestions/sug_api_01/decide",
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        None,
        Some(
            json!({
                "decision": "accept",
                "expected_revision": 1,
                "override_subject": "Confirmed dissent placement",
                "idempotency_key": "idem_sug_accept_001"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_no_store_headers(&headers);
    assert_eq!(accepted["suggestion"]["status"], "accepted");
    assert_eq!(
        accepted["created_memory"]["confirmation_status"],
        "confirmed"
    );
    assert_eq!(
        accepted["created_memory"]["subject"],
        "Confirmed dissent placement"
    );

    // Owner dismisses sug_api_02 -> `created_memory` MUST be omitted (OpenAPI non-nullable optional).
    let (status, _, dismissed) = send_raw(
        &h.owner_app,
        Method::POST,
        "/api/v1/memories/suggestions/sug_api_02/decide",
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        None,
        Some(
            json!({
                "decision": "dismiss",
                "expected_revision": 1
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(dismissed["suggestion"]["status"], "dismissed");
    assert!(
        dismissed
            .as_object()
            .unwrap()
            .get("created_memory")
            .is_none(),
        "dismissed suggestion result must omit created_memory to match OpenAPI schema"
    );
}

#[tokio::test]
async fn brief_snapshot_and_evidence_citation_projections_withhold_private_and_removed_details() {
    let h = boot_harness("brief_citations").await;

    // 1. Create a private memory, a room_shared memory, and a memory that will be forgotten.
    let (_, _, priv_mem) = send_raw(
        &h.owner_app,
        Method::POST,
        "/api/v1/memories",
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        None,
        Some(
            json!({
                "subject": "Ultra-private tax lot floor",
                "content": "Never sell synthetic lot alpha-99 below 145.50.",
                "scope": "user_private",
                "origin_evidence_ref": "evd_tax_01"
            })
            .to_string(),
        ),
    )
    .await;
    let priv_id = priv_mem["memory_id"].as_str().unwrap().to_owned();

    let (_, _, shared_mem) = send_raw(
        &h.owner_app,
        Method::POST,
        "/api/v1/memories",
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        None,
        Some(
            json!({
                "subject": "Night Wire consensus layout",
                "content": "Include primary filing citations before analyst commentary.",
                "scope": "room_shared",
                "room_id": "room_night_wire",
                "origin_evidence_ref": "ctb_layout_01"
            })
            .to_string(),
        ),
    )
    .await;
    let shared_id = shared_mem["memory_id"].as_str().unwrap().to_owned();

    let (_, _, doomed_mem) = send_raw(
        &h.owner_app,
        Method::POST,
        "/api/v1/memories",
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        None,
        Some(
            json!({
                "subject": "Removed medical expense note",
                "content": "Keep synthetic cash buffer for clinic invoice zeta-77.",
                "scope": "user_private"
            })
            .to_string(),
        ),
    )
    .await;
    let doomed_id = doomed_mem["memory_id"].as_str().unwrap().to_owned();

    // Forget the doomed memory immediately.
    let (status, _, _) = send_raw(
        &h.owner_app,
        Method::DELETE,
        &format!("/api/v1/memories/{doomed_id}"),
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Build a raw Brief snapshot referencing all three memories across both
    // `contributions[].memory_citations[]` and `evidence_items[].memory_citation`.
    let raw_brief = json!({
        "artifact_id": "art_brief_001",
        "room_id": "room_night_wire",
        "title": "Night Wire Morning Brief",
        "contributions": [
            {
                "contribution_id": "ctb_brief_01",
                "memory_citations": [
                    { "citation_id": "cit_priv_01", "memory_id": priv_id },
                    { "citation_id": "cit_shared_01", "memory_id": shared_id },
                    { "citation_id": "cit_deleted_01", "memory_id": doomed_id }
                ]
            }
        ],
        "evidence_items": [
            {
                "evidence_id": "evd_item_01",
                "label": "Ultra-private tax lot floor",
                "summary": "Never sell synthetic lot alpha-99 below 145.50.",
                "memory_citation": {
                    "citation_id": "cit_evd_priv",
                    "memory_id": priv_id
                }
            },
            {
                "evidence_id": "evd_item_02",
                "label": "Removed medical expense note",
                "summary": "Keep synthetic cash buffer for clinic invoice zeta-77.",
                "memory_citation": {
                    "citation_id": "cit_evd_del",
                    "memory_id": doomed_id
                }
            }
        ]
    });

    let owner_caller = resolve_human("prn_owner_human", "Demo Owner", PrincipalRole::Owner);
    let member_caller = resolve_human("prn_member_human", "Room Member", PrincipalRole::Member);
    let outsider_caller = resolve_human(
        "prn_outsider_human",
        "Outsider Reader",
        PrincipalRole::Reader,
    );

    // A. Owner projection: private & shared expandable; forgotten is opaque deleted.
    let mut owner_brief = raw_brief.clone();
    project_brief_snapshot_citations(&h.store, &owner_caller, &mut owner_brief, T0, T0_MS)
        .await
        .expect("project brief for owner");
    let owner_cits = owner_brief["contributions"][0]["memory_citations"]
        .as_array()
        .unwrap();
    assert_eq!(owner_cits[0]["visibility"], "owner_private");
    assert_eq!(owner_cits[0]["subject"], "Ultra-private tax lot floor");
    assert_eq!(owner_cits[0]["origin_evidence_ref"], "evd_tax_01");
    assert_eq!(owner_cits[1]["visibility"], "room_shared");
    assert_eq!(owner_cits[1]["subject"], "Night Wire consensus layout");
    assert_eq!(owner_cits[2]["visibility"], "deleted");
    assert_eq!(owner_cits[2]["display_label"], DELETED_CITATION_LABEL);
    assert_eq!(owner_cits[2]["redacted_reason"], DELETED_CITATION_REASON);
    assert!(owner_cits[2].get("subject").is_none());
    assert!(owner_cits[2].get("excerpt").is_none());
    assert!(
        !owner_brief.to_string().contains("zeta-77")
            && !owner_brief.to_string().contains("medical expense"),
        "forgotten memory content must never be reconstructed in Brief projections"
    );

    // B. Room member projection: room_shared expandable; private is opaque restricted; deleted is opaque deleted.
    let mut member_brief = raw_brief.clone();
    project_brief_snapshot_citations(&h.store, &member_caller, &mut member_brief, T0, T0_MS)
        .await
        .expect("project brief for member");
    let member_cits = member_brief["contributions"][0]["memory_citations"]
        .as_array()
        .unwrap();
    assert_eq!(member_cits[0]["visibility"], "restricted");
    assert_eq!(member_cits[0]["display_label"], RESTRICTED_CITATION_LABEL);
    assert_eq!(
        member_cits[0]["redacted_reason"],
        RESTRICTED_CITATION_REASON
    );
    assert!(member_cits[0].get("subject").is_none());
    assert!(member_cits[0].get("excerpt").is_none());
    assert!(member_cits[0].get("owner_principal_id").is_none());
    assert!(member_cits[0].get("scope").is_none());
    assert_eq!(member_cits[1]["visibility"], "room_shared");
    assert_eq!(member_cits[1]["subject"], "Night Wire consensus layout");
    assert_eq!(member_cits[2]["visibility"], "deleted");
    let member_serialized = member_brief.to_string();
    assert!(
        !member_serialized.contains("alpha-99")
            && !member_serialized.contains("tax lot")
            && !member_serialized.contains("zeta-77")
            && !member_serialized.contains("medical expense"),
        "restricted reader Brief projection must withhold all private and deleted labels, subjects and excerpts"
    );
    assert_eq!(
        member_brief["evidence_items"][0]["visibility"],
        "restricted"
    );
    assert_eq!(
        member_brief["evidence_items"][0]["label"],
        RESTRICTED_CITATION_LABEL
    );
    assert_eq!(member_brief["evidence_items"][1]["visibility"], "deleted");
    assert_eq!(
        member_brief["evidence_items"][1]["label"],
        DELETED_CITATION_LABEL
    );

    // C. Outsider projection: both private and room_shared are restricted,
    // and HTTP search/GET by outsider returns 0 hits / 403 Forbidden.
    let (status, _, outsider_search) = send_raw(
        &h.outsider_app,
        Method::GET,
        "/api/v1/memories?q=consensus",
        Some(&h.outsider_cookie),
        Some(LOOPBACK_HOST),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(outsider_search["total"], 0);

    let (status, _, outsider_get) = send_raw(
        &h.outsider_app,
        Method::GET,
        &format!("/api/v1/memories/{shared_id}"),
        Some(&h.outsider_cookie),
        Some(LOOPBACK_HOST),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(!outsider_get.to_string().contains("consensus"));

    let mut outsider_brief = raw_brief;
    project_brief_snapshot_citations(&h.store, &outsider_caller, &mut outsider_brief, T0, T0_MS)
        .await
        .expect("project brief for outsider");
    let outsider_serialized = outsider_brief.to_string();
    assert!(!outsider_serialized.contains("consensus layout"));
    assert!(!outsider_serialized.contains("tax lot"));
    assert!(!outsider_serialized.contains("zeta-77"));

    // D. Direct EvidenceItem and Contribution helper checks.
    let mut evd = json!({
        "evidence_id": "evd_direct_01",
        "label": "Ultra-private tax lot floor",
        "summary": "Never sell synthetic lot alpha-99 below 145.50."
    });
    let evd_cit = project_evidence_item_citation(
        &h.store,
        &member_caller,
        &mut evd,
        &priv_id,
        "cit_evd_direct",
        T0,
        T0_MS,
    )
    .await
    .expect("project evidence item");
    assert_eq!(evd_cit.visibility, "restricted");
    assert!(!evd.to_string().contains("alpha-99"));

    let mut contrib = json!({ "contribution_id": "ctb_direct_01" });
    let contrib_cits = project_contribution_citations(
        &h.store,
        &owner_caller,
        &mut contrib,
        &[("cit_c_01".to_owned(), shared_id)],
        T0,
        T0_MS,
    )
    .await
    .expect("project contribution citations");
    assert_eq!(contrib_cits.len(), 1);
    assert_eq!(contrib_cits[0].visibility, "room_shared");
}

#[tokio::test]
async fn idempotency_cache_blocks_bot_replay_and_forgetting_invalidates_cached_content() {
    let h = boot_harness("idem_security_and_forget").await;

    // 1. Owner creates a private memory with an idempotency key.
    let create_body = json!({
        "subject": "Private liquidity floor",
        "content": "Hold 30 percent synthetic reserve in vault-99.",
        "scope": "user_private",
        "idempotency_key": "idem_priv_create_99"
    })
    .to_string();
    let (status, _, created) = send_raw(
        &h.owner_app,
        Method::POST,
        "/api/v1/memories",
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        None,
        Some(create_body.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let mem_id = created["memory_id"].as_str().unwrap().to_owned();

    // 2. Owner updates the memory with a second idempotency key.
    let update_body = json!({
        "expected_revision": 1,
        "excluded_from_recall": true,
        "idempotency_key": "idem_priv_update_99"
    })
    .to_string();
    let (status, _, _) = send_raw(
        &h.owner_app,
        Method::PATCH,
        &format!("/api/v1/memories/{mem_id}"),
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        None,
        Some(update_body.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // 3. Bot sharing the same owner_principal_id replaying owner's idempotency keys
    // MUST receive 403 Forbidden (never 201/200 cached owner memory or 409 oracle).
    let (status, _, bot_create_replay) = send_raw(
        &h.bot_app,
        Method::POST,
        "/api/v1/memories",
        Some(&h.bot_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        None,
        Some(create_body.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(!bot_create_replay.to_string().contains("vault-99"));

    let (status, _, bot_create_probe) = send_raw(
        &h.bot_app,
        Method::POST,
        "/api/v1/memories",
        Some(&h.bot_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        None,
        Some(
            json!({
                "subject": "Probe",
                "content": "Probe body",
                "scope": "user_private",
                "idempotency_key": "idem_priv_create_99"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(bot_create_probe["code"], "forbidden");

    let (status, _, bot_update_replay) = send_raw(
        &h.bot_app,
        Method::PATCH,
        &format!("/api/v1/memories/{mem_id}"),
        Some(&h.bot_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        None,
        Some(update_body.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(!bot_update_replay.to_string().contains("vault-99"));

    // 4. Owner forgets the memory; replaying prior create/update idempotency keys
    // MUST return 404 NotFound without leaking or resurrecting forgotten content.
    let (status, _, _) = send_raw(
        &h.owner_app,
        Method::DELETE,
        &format!("/api/v1/memories/{mem_id}"),
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _, replay_after_forget_create) = send_raw(
        &h.owner_app,
        Method::POST,
        "/api/v1/memories",
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        None,
        Some(create_body),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(!replay_after_forget_create.to_string().contains("vault-99"));

    let (status, _, replay_after_forget_update) = send_raw(
        &h.owner_app,
        Method::PATCH,
        &format!("/api/v1/memories/{mem_id}"),
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        None,
        Some(update_body),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(!replay_after_forget_update.to_string().contains("vault-99"));

    // Confirm forgotten memory was NOT resurrected in the store.
    let (status, _, listed) = send_raw(
        &h.owner_app,
        Method::GET,
        "/api/v1/memories?q=vault-99&include_excluded=true&include_superseded=true",
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed["total"], 0);

    // 5. Verify suggestion-accept and correction idempotency caches are also
    // invalidated when the resulting memory is forgotten.
    let bot = resolve_bot(
        "bot_desk_wire",
        "prn_owner_human",
        "room_night_wire",
        "run_idem_sug",
    );
    h.store
        .propose_suggestion(
            &bot,
            ProposeSuggestionRequest {
                suggestion_id: Some("sug_idem_forget_01".to_owned()),
                owner_principal_id: PrincipalId::parse("prn_owner_human").unwrap(),
                proposing_bot_display_name: "Desk Wire".to_owned(),
                origin_evidence_ref: ResourceId::parse("ctb_idem_01").unwrap(),
                proposed_subject: "Ephemeral suggestion secret".to_owned(),
                proposed_content: "Private sentinel sigma-42.".to_owned(),
                proposed_scope: MemoryScope::UserPrivate,
                proposed_room_id: None,
                proposed_bot_id: None,
                confidence: 0.8,
                expires_at: None,
                now: T0.to_owned(),
                timestamp_epoch_ms: T0_MS,
            },
        )
        .await
        .expect("propose suggestion");

    let accept_body = json!({
        "decision": "accept",
        "expected_revision": 1,
        "idempotency_key": "idem_sug_forget_42"
    })
    .to_string();
    let (status, _, accepted) = send_raw(
        &h.owner_app,
        Method::POST,
        "/api/v1/memories/suggestions/sug_idem_forget_01/decide",
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        None,
        Some(accept_body.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let accepted_mem_id = accepted["created_memory"]["memory_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let correct_body = json!({
        "expected_revision": 1,
        "corrected_content": "Updated private sentinel sigma-43.",
        "idempotency_key": "idem_corr_forget_43"
    })
    .to_string();
    let (status, _, corrected) = send_raw(
        &h.owner_app,
        Method::POST,
        &format!("/api/v1/memories/{accepted_mem_id}/correct"),
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        None,
        Some(correct_body.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let corrected_mem_id = corrected["current_memory"]["memory_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Forget both v1 and v2; replaying accept or correct idempotency keys must return 404.
    for mid in [&accepted_mem_id, &corrected_mem_id] {
        let (status, _, _) = send_raw(
            &h.owner_app,
            Method::DELETE,
            &format!("/api/v1/memories/{mid}"),
            Some(&h.owner_cookie),
            Some(LOOPBACK_HOST),
            Some(LOOPBACK_ORIGIN),
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    let (status, _, accept_replay) = send_raw(
        &h.owner_app,
        Method::POST,
        "/api/v1/memories/suggestions/sug_idem_forget_01/decide",
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        None,
        Some(accept_body),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(!accept_replay.to_string().contains("sigma-42"));

    let (status, _, correct_replay) = send_raw(
        &h.owner_app,
        Method::POST,
        &format!("/api/v1/memories/{accepted_mem_id}/correct"),
        Some(&h.owner_cookie),
        Some(LOOPBACK_HOST),
        Some(LOOPBACK_ORIGIN),
        None,
        Some(correct_body),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(!correct_replay.to_string().contains("sigma-43"));
}
