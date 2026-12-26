//! End-to-end principal, room and bot isolation verification across REST,
//! preferences, submissions, SSE publication/replay, context/memory retrieval,
//! scripted tool brokerage, caching, diagnostics and live membership revocation.

#![forbid(unsafe_code)]

use axum::body::{Body, to_bytes};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, COOKIE, HOST, ORIGIN};
use axum::http::{Method, Request, StatusCode};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use terminalq_api::health::{LiveDependencies, diagnostic_lines};
use terminalq_api::sse::{SseLimits, SseService, SubscribeError};
use terminalq_domain::authorization::{
    AccessAction, AuthorizationError, authorize_resource_in_room, authorize_room, read_snapshot,
};
use terminalq_domain::ids::{EventId, IdempotencyKey};
use terminalq_domain::room::{Resource, ResourceId, ResourceScope, Room, RoomError, RoomId};
use terminalq_qualification::fixtures::{
    COLLABORATOR_PRINCIPAL, DEFAULT_HEARTBEAT_TIMESTAMP, FixedUtcClock, NIGHT_WIRE_ROOM_ID,
    OUTSIDER_PRINCIPAL, OWNER_PRINCIPAL, QualificationFixture, RISK_BOT_PRINCIPAL,
    SCRIPTED_ROOM_ID, SECONDARY_ROOM_ID, SYNTHETIC_HOST, SYNTHETIC_ORIGIN, ScriptedToolBroker,
    SyntheticPrincipal, SyntheticRoomSeed, ToolBrokerError, ToolCallRequest, WIRE_BOT_PRINCIPAL,
};
use terminalq_qualification::harness::{
    HarnessConfig, HarnessError, HttpJsonResponse, PrincipalClient, SyntheticQualificationHarness,
};
use terminalq_qualification::scenario::{QualificationScenario, ScenarioError, execute_scenario};
use terminalq_runtime::adapters::ScriptedAdapter;
use terminalq_runtime::clock::ScriptedClock;
use terminalq_runtime::ids::ScriptedIdentifiers;
use terminalq_runtime::submission::NIGHT_WIRE_STARTER_PROMPT;
use terminalq_runtime::synthetic::{
    ScriptedScheduler, SyntheticError, SyntheticEventType, SyntheticJob, SyntheticPlan,
};
use terminalq_store::events::{EventStoreError, ReplayCursor, ReplayLimits};
use terminalq_store::idempotency::RequestFingerprint;
use terminalq_store::preferences::PreferenceError;
use terminalq_store::tx::{
    CreateResourceMutation, MutationError, NewEvent, UpdateResourceMutation,
};

const PRIVATE_ALPHA_ROOM_ID: &str = "room_private_alpha";
const NONEXISTENT_ROOM_ID: &str = "room_nonexistent_ghost";

const PRIVATE_ALPHA_TITLE: &str = "Alpha Confidential Desk Vault";
const PRIVATE_ALPHA_CANARY: &str = "CANARY-ALPHA-VAULT-918273";
const SECONDARY_PRIVATE_CANARY: &str = "CANARY-SECONDARY-BOOK-445566";
const SCRIPTED_PRIVATE_CANARY: &str = "CANARY-SCRIPTED-CONTEXT-331199";
const POST_REVOCATION_CANARY: &str = "CANARY-POST-REVOCATION-771904";
const BOT_TOOL_PRIVATE_CANARY: &str = "CANARY-TOOL-HOLDINGS-602148";

const ALL_PRIVATE_CANARIES: &[&str] = &[
    PRIVATE_ALPHA_TITLE,
    PRIVATE_ALPHA_CANARY,
    SECONDARY_PRIVATE_CANARY,
    SCRIPTED_PRIVATE_CANARY,
    POST_REVOCATION_CANARY,
    BOT_TOOL_PRIVATE_CANARY,
];

/// Independent authenticated human owner for `room_private_alpha`.
const SECOND_OWNER_PRINCIPAL: SyntheticPrincipal = SyntheticPrincipal {
    principal_id: "prn_second_owner_human",
    kind: "human",
    display_name: "Independent Desk Owner",
    role: "owner",
    owner_principal_id: None,
};

/// Independent specialist bot owned by `SECOND_OWNER_PRINCIPAL` and scoped
/// strictly to `room_private_alpha`.
const SECOND_BOT_PRINCIPAL: SyntheticPrincipal = SyntheticPrincipal {
    principal_id: "prn_second_bot",
    kind: "bot",
    display_name: "Alpha Desk Bot",
    role: "bot",
    owner_principal_id: Some("prn_second_owner_human"),
};

fn multi_tenant_fixture() -> QualificationFixture {
    let mut fixture = QualificationFixture::night_wire_default().expect("default fixture");
    fixture.principals.push(SECOND_OWNER_PRINCIPAL);
    fixture.principals.push(SECOND_BOT_PRINCIPAL);
    fixture.rooms.push(SyntheticRoomSeed::new(
        PRIVATE_ALPHA_ROOM_ID,
        PRIVATE_ALPHA_TITLE,
        SECOND_OWNER_PRINCIPAL.principal_id,
        [SECOND_BOT_PRINCIPAL.principal_id],
    ));
    fixture
}

async fn seed_materialized_room_snapshot(
    harness: &SyntheticQualificationHarness,
    room_id: &str,
    canary: &str,
    title: &str,
) {
    let snapshot = json!({
        "room": {
            "room_id": room_id,
            "title": title,
            "revision": 3
        },
        "mode": "synthetic",
        "synthetic": true,
        "summary": canary,
        "contributions": [
            {
                "room_id": room_id,
                "title": title,
                "summary": canary
            }
        ]
    });
    sqlx::query(
        "INSERT OR REPLACE INTO room_snapshots (room_id, revision, snapshot_json, updated_at) \
         VALUES (?, 3, ?, '2026-01-15T14:30:00Z')",
    )
    .bind(room_id)
    .bind(snapshot.to_string())
    .execute(harness.pool())
    .await
    .expect("seed materialized room snapshot");
}

struct ContributionFixture<'a> {
    room_id: &'a str,
    actor: SyntheticPrincipal,
    resource_id: &'a str,
    event_id: &'a str,
    idempotency_key: &'a str,
    title: &'a str,
    summary: &'a str,
    occurred_at: &'a str,
}

async fn commit_room_contribution(
    harness: &SyntheticQualificationHarness,
    spec: ContributionFixture<'_>,
) {
    let payload = json!({
        "contribution_id": spec.resource_id,
        "order": 1,
        "author": {
            "principal_id": spec.actor.principal_id,
            "kind": spec.actor.kind,
            "display_name": spec.actor.display_name
        },
        "contribution_kind": "dispatch",
        "title": spec.title,
        "summary": spec.summary,
        "status": "filed",
        "stance": "neutral"
    });
    let event = NewEvent::new(
        EventId::parse(spec.event_id).expect("event id"),
        "contribution.created",
        payload.to_string(),
        spec.occurred_at,
    )
    .expect("valid contribution event");
    let mutation = CreateResourceMutation {
        actor_principal_id: spec.actor.principal_id().expect("actor id"),
        operation: "isolation.contribution".to_owned(),
        idempotency_key: IdempotencyKey::parse(spec.idempotency_key).expect("idempotency key"),
        request_fingerprint: RequestFingerprint::from_bytes(format!(
            "{}:{}:{}",
            spec.room_id, spec.resource_id, spec.summary
        )),
        room_id: RoomId::parse(spec.room_id).expect("room id"),
        resource_id: ResourceId::parse(spec.resource_id).expect("resource id"),
        expected_room_revision: None,
        unmatchable_expected_room_revision: None,
        final_room_revision_json_pointer: None,
        state_json: json!({
            "kind": "isolation_note",
            "title": spec.title,
            "summary": spec.summary,
            "synthetic": true
        })
        .to_string(),
        occurred_at: spec.occurred_at.to_owned(),
        events: vec![event],
    };
    harness
        .mutations()
        .create_resource(mutation)
        .await
        .expect("commit isolated room contribution");
}

fn assert_no_private_content(surface: &str, serialized: &str, extra_forbidden: &[&str]) {
    for canary in ALL_PRIVATE_CANARIES.iter().chain(extra_forbidden.iter()) {
        assert!(
            !serialized.contains(canary),
            "private content {canary:?} leaked on {surface}: {serialized}"
        );
    }
}

fn assert_cache_control_no_store(surface: &str, headers: &axum::http::HeaderMap) {
    let cache_control = headers
        .get(CACHE_CONTROL)
        .and_then(|value| value.to_str().ok());
    assert_eq!(
        cache_control,
        Some("no-store"),
        "{surface} must emit Cache-Control: no-store"
    );
}

fn assert_problem_refusal(
    surface: &str,
    response: &HttpJsonResponse,
    expected_status: StatusCode,
    expected_code: &str,
    extra_forbidden: &[&str],
) {
    assert_eq!(
        response.status, expected_status,
        "{surface} returned unexpected status: {}",
        response.body
    );
    assert_cache_control_no_store(surface, &response.headers);
    let content_type = response
        .headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok());
    assert_eq!(
        content_type,
        Some("application/problem+json"),
        "{surface} refusal must use RFC 9457 application/problem+json"
    );
    assert_eq!(
        response.body["status"].as_u64(),
        Some(u64::from(expected_status.as_u16())),
        "{surface} problem status mismatch"
    );
    assert_eq!(
        response.body["code"].as_str(),
        Some(expected_code),
        "{surface} problem code mismatch: {}",
        response.body
    );
    let rendered = response.body.to_string();
    assert_no_private_content(surface, &rendered, extra_forbidden);
}

async fn read_response_json(response: axum::http::Response<Body>) -> HttpJsonResponse {
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), 1024 * 1024)
        .await
        .expect("read bounded HTTP body");
    let body: Value = serde_json::from_slice(&bytes).expect("parse problem/JSON body");
    HttpJsonResponse {
        status,
        headers,
        body,
    }
}

async fn request_with_custom_cookie(
    client: &PrincipalClient,
    method: Method,
    path: &str,
    cookie_header: Option<&str>,
    body: Option<Value>,
) -> HttpJsonResponse {
    let mut builder = Request::builder()
        .method(method.clone())
        .uri(path)
        .header(HOST, SYNTHETIC_HOST);
    if method != Method::GET {
        builder = builder.header(ORIGIN, SYNTHETIC_ORIGIN);
    }
    if let Some(cookie) = cookie_header {
        builder = builder.header(COOKIE, cookie);
    }
    let request = match body {
        Some(payload) => builder
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(payload.to_string()))
            .expect("build JSON request"),
        None => builder.body(Body::empty()).expect("build empty request"),
    };
    let response = client.send(request).await.expect("dispatch raw request");
    read_response_json(response).await
}

fn night_wire_scenario_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../scenarios/qualification/night-wire.json")
}

#[tokio::test]
async fn independent_principals_and_rooms_are_isolated_across_rest_snapshots_submissions_and_preferences()
 {
    let fixture = multi_tenant_fixture();
    let harness = SyntheticQualificationHarness::boot(&fixture, HarnessConfig::default())
        .await
        .expect("boot multi-tenant isolation harness");

    seed_materialized_room_snapshot(
        &harness,
        SECONDARY_ROOM_ID,
        SECONDARY_PRIVATE_CANARY,
        "Qualification Secondary Room",
    )
    .await;
    seed_materialized_room_snapshot(
        &harness,
        PRIVATE_ALPHA_ROOM_ID,
        PRIVATE_ALPHA_CANARY,
        PRIVATE_ALPHA_TITLE,
    )
    .await;

    let owner = harness
        .authenticated_client(OWNER_PRINCIPAL)
        .await
        .expect("authenticate owner");
    let collaborator = harness
        .authenticated_client(COLLABORATOR_PRINCIPAL)
        .await
        .expect("authenticate collaborator");
    let outsider = harness
        .authenticated_client(OUTSIDER_PRINCIPAL)
        .await
        .expect("authenticate outsider");
    let second_owner = harness
        .authenticated_client(SECOND_OWNER_PRINCIPAL)
        .await
        .expect("authenticate second owner");
    let wire_bot = harness
        .authenticated_client(WIRE_BOT_PRINCIPAL)
        .await
        .expect("authenticate wire bot");
    let second_bot = harness
        .authenticated_client(SECOND_BOT_PRINCIPAL)
        .await
        .expect("authenticate second bot");

    // 1. Session identity & cookie isolation + loopback/origin trust guards.
    let owner_cookie = owner.cookie().expect("owner cookie");
    let second_owner_cookie = second_owner.cookie().expect("second owner cookie");
    assert_ne!(owner_cookie, second_owner_cookie);
    let owner_secret = owner_cookie
        .strip_prefix("tq_session=")
        .expect("owner cookie value");
    let second_owner_secret = second_owner_cookie
        .strip_prefix("tq_session=")
        .expect("second owner cookie value");

    for (client, expected_principal, forbidden_cookie) in [
        (&owner, OWNER_PRINCIPAL, second_owner_secret),
        (&collaborator, COLLABORATOR_PRINCIPAL, owner_secret),
        (&outsider, OUTSIDER_PRINCIPAL, owner_secret),
        (&second_owner, SECOND_OWNER_PRINCIPAL, owner_secret),
        (&wire_bot, WIRE_BOT_PRINCIPAL, owner_secret),
        (&second_bot, SECOND_BOT_PRINCIPAL, second_owner_secret),
    ] {
        let session = client.get_session().await.expect("get session");
        assert_eq!(session.status, StatusCode::OK);
        assert_cache_control_no_store("GET /api/v1/session", &session.headers);
        assert_eq!(
            session.body["principal"]["principal_id"],
            expected_principal.principal_id
        );
        assert_eq!(session.body["principal"]["kind"], expected_principal.kind);
        assert_no_private_content(
            "GET /api/v1/session",
            &session.body.to_string(),
            &[owner_secret, second_owner_secret, forbidden_cookie],
        );
    }

    // Presenting one principal's opaque cookie to another principal's session
    // router, or smuggling duplicate `tq_session` cookies, fails closed with 401.
    let cross_cookie = request_with_custom_cookie(
        &second_owner,
        Method::GET,
        "/api/v1/session",
        Some(owner_cookie),
        None,
    )
    .await;
    assert_problem_refusal(
        "cross-session cookie replay",
        &cross_cookie,
        StatusCode::UNAUTHORIZED,
        "unauthorized",
        &[owner_secret, second_owner_secret],
    );
    let duplicate_cookie_header = format!("{owner_cookie}; {second_owner_cookie}");
    let smuggled_cookie = request_with_custom_cookie(
        &owner,
        Method::GET,
        "/api/v1/session",
        Some(&duplicate_cookie_header),
        None,
    )
    .await;
    assert_problem_refusal(
        "duplicate tq_session cookie smuggling",
        &smuggled_cookie,
        StatusCode::UNAUTHORIZED,
        "unauthorized",
        &[owner_secret, second_owner_secret],
    );

    // Unauthenticated requests to every protected surface fail closed with 401.
    for (method, path, body) in [
        (Method::GET, "/api/v1/session", None),
        (Method::GET, "/api/v1/preferences", None),
        (
            Method::PUT,
            "/api/v1/preferences",
            Some(json!({"last_selected_room_id": NIGHT_WIRE_ROOM_ID})),
        ),
        (Method::GET, "/api/v1/rooms/room_night_wire/snapshot", None),
        (
            Method::POST,
            "/api/v1/rooms/room_night_wire/submissions",
            Some(json!({
                "prompt": NIGHT_WIRE_STARTER_PROMPT,
                "idempotency_key": "unauth-submit:0001"
            })),
        ),
    ] {
        let unauth = request_with_custom_cookie(&owner, method, path, None, body).await;
        assert_problem_refusal(
            path,
            &unauth,
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            &[owner_secret],
        );
    }
    let unauth_sse = owner
        .open_sse_response(NIGHT_WIRE_ROOM_ID, None, false)
        .await
        .expect("unauthenticated SSE");
    let unauth_sse_json = read_response_json(unauth_sse).await;
    assert_problem_refusal(
        "unauthenticated SSE",
        &unauth_sse_json,
        StatusCode::UNAUTHORIZED,
        "unauthorized",
        &[],
    );

    // Untrusted Host (DNS rebinding) and cross-origin mutations are rejected before handlers.
    let bad_host_req = Request::builder()
        .method(Method::GET)
        .uri("/api/v1/rooms/room_night_wire/snapshot")
        .header(HOST, "evil.example.test:7313")
        .header(COOKIE, owner_cookie)
        .body(Body::empty())
        .expect("bad host request");
    let bad_host_resp = read_response_json(owner.send(bad_host_req).await.expect("dispatch")).await;
    assert_problem_refusal(
        "untrusted Host header",
        &bad_host_resp,
        StatusCode::FORBIDDEN,
        "forbidden_host",
        &[],
    );

    let bad_origin_req = Request::builder()
        .method(Method::PUT)
        .uri("/api/v1/preferences")
        .header(HOST, SYNTHETIC_HOST)
        .header(ORIGIN, "http://evil.example.test:7313")
        .header(COOKIE, owner_cookie)
        .header(CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({"last_selected_room_id": NIGHT_WIRE_ROOM_ID}).to_string(),
        ))
        .expect("bad origin request");
    let bad_origin_resp =
        read_response_json(owner.send(bad_origin_req).await.expect("dispatch")).await;
    assert_problem_refusal(
        "cross-origin PUT preferences",
        &bad_origin_resp,
        StatusCode::FORBIDDEN,
        "forbidden_origin",
        &[],
    );

    // 2. Owner files Night Wire submission; verify REST snapshot isolation across all rooms.
    let owner_submit = owner
        .submit_night_wire(
            NIGHT_WIRE_ROOM_ID,
            NIGHT_WIRE_STARTER_PROMPT,
            "shared-idem-key:0001",
            Some(0),
        )
        .await
        .expect("owner Night Wire submission");
    assert_eq!(owner_submit.status, StatusCode::OK);
    assert_cache_control_no_store("POST submissions", &owner_submit.headers);
    let owner_submission_id = owner_submit.body["submission_id"]
        .as_str()
        .expect("owner submission_id")
        .to_owned();

    // Authorized Night Wire members can read snapshot; non-members receive 404 indistinguishable
    // from a nonexistent room and zero Night Wire content.
    for authorized in [&owner, &collaborator, &wire_bot] {
        let snap = authorized
            .get_room_snapshot(NIGHT_WIRE_ROOM_ID)
            .await
            .expect("authorized Night Wire snapshot");
        assert_eq!(snap.status, StatusCode::OK);
        assert_cache_control_no_store("GET Night Wire snapshot", &snap.headers);
        assert_eq!(snap.body["room"]["room_id"], NIGHT_WIRE_ROOM_ID);
        assert_eq!(snap.body["counts"]["dispatches"], 1);
    }
    let ghost_snapshot = outsider
        .get_room_snapshot(NONEXISTENT_ROOM_ID)
        .await
        .expect("nonexistent room snapshot");
    assert_problem_refusal(
        "nonexistent room snapshot",
        &ghost_snapshot,
        StatusCode::NOT_FOUND,
        "room_not_found",
        &[owner_submission_id.as_str()],
    );
    for unauthorized in [&outsider, &second_owner, &second_bot] {
        let denied = unauthorized
            .get_room_snapshot(NIGHT_WIRE_ROOM_ID)
            .await
            .expect("unauthorized Night Wire snapshot");
        assert_problem_refusal(
            "unauthorized Night Wire snapshot",
            &denied,
            StatusCode::NOT_FOUND,
            "room_not_found",
            &[
                owner_submission_id.as_str(),
                "Night Wire",
                "Risk Desk",
                "Desk Wire",
            ],
        );
        assert_eq!(denied.body["code"], ghost_snapshot.body["code"]);
        assert_eq!(denied.body["detail"], ghost_snapshot.body["detail"]);
    }

    // Room B (`room_private_alpha`) is readable only by `second_owner` and `second_bot`.
    for authorized in [&second_owner, &second_bot] {
        let alpha_snap = authorized
            .get_room_snapshot(PRIVATE_ALPHA_ROOM_ID)
            .await
            .expect("authorized alpha snapshot");
        assert_eq!(alpha_snap.status, StatusCode::OK);
        assert_cache_control_no_store("GET alpha snapshot", &alpha_snap.headers);
        assert_eq!(alpha_snap.body["room"]["room_id"], PRIVATE_ALPHA_ROOM_ID);
        assert_eq!(alpha_snap.body["summary"], PRIVATE_ALPHA_CANARY);
    }
    for unauthorized in [&owner, &collaborator, &outsider, &wire_bot] {
        let denied = unauthorized
            .get_room_snapshot(PRIVATE_ALPHA_ROOM_ID)
            .await
            .expect("unauthorized alpha snapshot");
        assert_problem_refusal(
            "unauthorized alpha snapshot",
            &denied,
            StatusCode::NOT_FOUND,
            "room_not_found",
            &[],
        );
    }

    // Secondary room (`SECONDARY_ROOM_ID`) includes owner + collaborator ONLY (not bots or outsiders).
    for authorized in [&owner, &collaborator] {
        let sec_snap = authorized
            .get_room_snapshot(SECONDARY_ROOM_ID)
            .await
            .expect("authorized secondary snapshot");
        assert_eq!(sec_snap.status, StatusCode::OK);
        assert_eq!(sec_snap.body["summary"], SECONDARY_PRIVATE_CANARY);
    }
    for unauthorized in [&outsider, &second_owner, &wire_bot, &second_bot] {
        let denied = unauthorized
            .get_room_snapshot(SECONDARY_ROOM_ID)
            .await
            .expect("unauthorized secondary snapshot");
        assert_problem_refusal(
            "unauthorized secondary snapshot",
            &denied,
            StatusCode::NOT_FOUND,
            "room_not_found",
            &[],
        );
    }

    // 3. REST submission isolation & actor-scoped idempotency boundaries.
    let events_before_denied = harness
        .durable_event_envelopes(NIGHT_WIRE_ROOM_ID)
        .await
        .expect("durable events before denied submissions")
        .len();
    for unauthorized in [&outsider, &second_owner, &second_bot] {
        let denied_submit = unauthorized
            .submit_night_wire(
                NIGHT_WIRE_ROOM_ID,
                NIGHT_WIRE_STARTER_PROMPT,
                "shared-idem-key:0001",
                None,
            )
            .await
            .expect("unauthorized submission attempt");
        assert_problem_refusal(
            "unauthorized submission replay of owner idempotency key",
            &denied_submit,
            StatusCode::FORBIDDEN,
            "forbidden",
            &[owner_submission_id.as_str()],
        );
    }
    let events_after_denied = harness
        .durable_event_envelopes(NIGHT_WIRE_ROOM_ID)
        .await
        .expect("durable events after denied submissions")
        .len();
    assert_eq!(
        events_before_denied, events_after_denied,
        "denied submissions must never append durable events"
    );

    // Wire bot is a member of Night Wire, NOT of `room_private_alpha` -> 403 Forbidden.
    let wire_bot_alpha_submit = wire_bot
        .submit_night_wire(
            PRIVATE_ALPHA_ROOM_ID,
            NIGHT_WIRE_STARTER_PROMPT,
            "wire-bot-alpha:0001",
            None,
        )
        .await
        .expect("wire_bot submission on foreign room");
    assert_problem_refusal(
        "bot cross-room submission",
        &wire_bot_alpha_submit,
        StatusCode::FORBIDDEN,
        "forbidden",
        &[],
    );

    // Collaborator (authorized member of Night Wire) uses the EXACT SAME idempotency_key
    // as owner; actor-scoped idempotency must isolate them so collaborator neither replays
    // owner's receipt nor hits an idempotency conflict.
    let collab_submit = collaborator
        .submit_night_wire(
            NIGHT_WIRE_ROOM_ID,
            NIGHT_WIRE_STARTER_PROMPT,
            "shared-idem-key:0001",
            None,
        )
        .await
        .expect("collaborator submission with same idempotency key as owner");
    assert_eq!(collab_submit.status, StatusCode::OK);
    let collab_submission_id = collab_submit.body["submission_id"]
        .as_str()
        .expect("collaborator submission_id");
    assert_ne!(
        collab_submission_id, owner_submission_id,
        "actor-scoped idempotency must keep independent actors isolated on identical keys"
    );

    // Owner retrying their own key replays ONLY owner's receipt, not collaborator's.
    let owner_replay = owner
        .submit_night_wire(
            NIGHT_WIRE_ROOM_ID,
            NIGHT_WIRE_STARTER_PROMPT,
            "shared-idem-key:0001",
            Some(0),
        )
        .await
        .expect("owner idempotent retry");
    assert_eq!(owner_replay.status, StatusCode::OK);
    assert_eq!(owner_replay.body["submission_id"], owner_submission_id);

    // 4. Per-principal preferences isolation.
    let owner_pref_put = owner
        .put_preferences(Some(SECONDARY_ROOM_ID), Some(0))
        .await
        .expect("owner set preference");
    assert_eq!(owner_pref_put.status, StatusCode::OK);
    assert_eq!(
        owner_pref_put.body["last_selected_room_id"],
        SECONDARY_ROOM_ID
    );
    assert_eq!(owner_pref_put.body["last_selected_status"], "available");

    let second_owner_pref_put = second_owner
        .put_preferences(Some(PRIVATE_ALPHA_ROOM_ID), Some(0))
        .await
        .expect("second owner set preference");
    assert_eq!(second_owner_pref_put.status, StatusCode::OK);
    assert_eq!(
        second_owner_pref_put.body["last_selected_room_id"],
        PRIVATE_ALPHA_ROOM_ID
    );

    // Outsider's preference read is completely isolated from owner and second_owner.
    let outsider_prefs = outsider
        .get_preferences()
        .await
        .expect("outsider read preferences");
    assert_eq!(outsider_prefs.status, StatusCode::OK);
    assert_cache_control_no_store("GET /api/v1/preferences", &outsider_prefs.headers);
    assert_eq!(
        outsider_prefs.body["principal_id"],
        OUTSIDER_PRINCIPAL.principal_id
    );
    assert!(outsider_prefs.body["last_selected_room_id"].is_null());
    assert_eq!(outsider_prefs.body["last_selected_status"], "none");
    assert_eq!(outsider_prefs.body["revision"], 0);
    assert_no_private_content(
        "outsider preferences",
        &outsider_prefs.body.to_string(),
        &[SECONDARY_ROOM_ID, PRIVATE_ALPHA_ROOM_ID],
    );

    // Cross-room unauthorized preference writes fail with 403 and do not mutate stored state.
    for (client, forbidden_room) in [
        (&owner, PRIVATE_ALPHA_ROOM_ID),
        (&collaborator, PRIVATE_ALPHA_ROOM_ID),
        (&outsider, NIGHT_WIRE_ROOM_ID),
        (&outsider, PRIVATE_ALPHA_ROOM_ID),
        (&second_owner, NIGHT_WIRE_ROOM_ID),
        (&second_owner, SECONDARY_ROOM_ID),
        (&wire_bot, SECONDARY_ROOM_ID),
        (&wire_bot, PRIVATE_ALPHA_ROOM_ID),
        (&second_bot, NIGHT_WIRE_ROOM_ID),
    ] {
        let denied_pref = client
            .put_preferences(Some(forbidden_room), None)
            .await
            .expect("unauthorized preference update");
        assert_problem_refusal(
            "unauthorized PUT /api/v1/preferences",
            &denied_pref,
            StatusCode::FORBIDDEN,
            "forbidden",
            &[],
        );
    }
    let owner_prefs_after = owner.get_preferences().await.expect("owner prefs intact");
    assert_eq!(
        owner_prefs_after.body["last_selected_room_id"],
        SECONDARY_ROOM_ID
    );
    assert_eq!(owner_prefs_after.body["revision"], 1);

    drop(owner);
    drop(collaborator);
    drop(outsider);
    drop(second_owner);
    drop(wire_bot);
    drop(second_bot);
    harness.shutdown().await.expect("shutdown harness");
}

#[tokio::test]
async fn sse_publication_and_replay_isolate_rooms_and_principals() {
    let fixture = multi_tenant_fixture();
    let harness = SyntheticQualificationHarness::boot(&fixture, HarnessConfig::default())
        .await
        .expect("boot SSE isolation harness");

    let owner = harness
        .authenticated_client(OWNER_PRINCIPAL)
        .await
        .expect("owner");
    let collaborator = harness
        .authenticated_client(COLLABORATOR_PRINCIPAL)
        .await
        .expect("collaborator");
    let outsider = harness
        .authenticated_client(OUTSIDER_PRINCIPAL)
        .await
        .expect("outsider");
    let second_owner = harness
        .authenticated_client(SECOND_OWNER_PRINCIPAL)
        .await
        .expect("second_owner");
    let wire_bot = harness
        .authenticated_client(WIRE_BOT_PRINCIPAL)
        .await
        .expect("wire_bot");
    let second_bot = harness
        .authenticated_client(SECOND_BOT_PRINCIPAL)
        .await
        .expect("second_bot");

    // 1. Live cross-room publication isolation: open concurrent SSE streams on
    //    `SCRIPTED_ROOM_ID` (collaborator) and `PRIVATE_ALPHA_ROOM_ID` (second_owner).
    let mut scripted_sse = collaborator
        .open_sse_stream(SCRIPTED_ROOM_ID, None)
        .await
        .expect("collaborator opens SCRIPTED_ROOM_ID SSE");
    let mut alpha_sse = second_owner
        .open_sse_stream(PRIVATE_ALPHA_ROOM_ID, None)
        .await
        .expect("second_owner opens PRIVATE_ALPHA_ROOM_ID SSE");

    // Commit private events into THREE different rooms while both streams are live.
    commit_room_contribution(
        &harness,
        ContributionFixture {
            room_id: SCRIPTED_ROOM_ID,
            actor: OWNER_PRINCIPAL,
            resource_id: "ctb_scripted_iso_01",
            event_id: "evt_scripted_iso.0001",
            idempotency_key: "scripted-iso:0001",
            title: "Scripted Room Update",
            summary: SCRIPTED_PRIVATE_CANARY,
            occurred_at: "2026-01-15T14:30:01Z",
        },
    )
    .await;

    let nw_resp = owner
        .submit_night_wire(
            NIGHT_WIRE_ROOM_ID,
            NIGHT_WIRE_STARTER_PROMPT,
            "sse-iso-nw:0001",
            Some(0),
        )
        .await
        .expect("owner Night Wire submission");
    assert_eq!(nw_resp.status, StatusCode::OK);

    commit_room_contribution(
        &harness,
        ContributionFixture {
            room_id: PRIVATE_ALPHA_ROOM_ID,
            actor: SECOND_OWNER_PRINCIPAL,
            resource_id: "ctb_alpha_iso_01",
            event_id: "evt_alpha_iso.0001",
            idempotency_key: "alpha-iso:0001",
            title: PRIVATE_ALPHA_TITLE,
            summary: PRIVATE_ALPHA_CANARY,
            occurred_at: "2026-01-15T14:30:02Z",
        },
    )
    .await;

    // Commit a second event in `SCRIPTED_ROOM_ID` AFTER the Night Wire and Alpha
    // commits so observing seq 1 then seq 2 proves zero interleaved cross-room leaks.
    commit_room_contribution(
        &harness,
        ContributionFixture {
            room_id: SCRIPTED_ROOM_ID,
            actor: OWNER_PRINCIPAL,
            resource_id: "ctb_scripted_iso_02",
            event_id: "evt_scripted_iso.0002",
            idempotency_key: "scripted-iso:0002",
            title: "Scripted Room Follow-up",
            summary: SCRIPTED_PRIVATE_CANARY,
            occurred_at: "2026-01-15T14:30:03Z",
        },
    )
    .await;

    // `collaborator` on `SCRIPTED_ROOM_ID` receives ONLY its own room's two events.
    let scripted_frames = scripted_sse
        .collect_domain_events(2, Duration::from_secs(5))
        .await
        .expect("receive scripted room events");
    assert_eq!(
        scripted_frames.iter().map(|f| f.id).collect::<Vec<_>>(),
        vec![Some(1), Some(2)]
    );
    for frame in &scripted_frames {
        assert_eq!(frame.data["room_id"], SCRIPTED_ROOM_ID);
        assert_eq!(frame.data["payload"]["summary"], SCRIPTED_PRIVATE_CANARY);
        let scripted_serialized = frame.data.to_string();
        for foreign in [
            PRIVATE_ALPHA_TITLE,
            PRIVATE_ALPHA_CANARY,
            SECONDARY_PRIVATE_CANARY,
            POST_REVOCATION_CANARY,
            BOT_TOOL_PRIVATE_CANARY,
            PRIVATE_ALPHA_ROOM_ID,
            NIGHT_WIRE_ROOM_ID,
        ] {
            assert!(
                !scripted_serialized.contains(foreign),
                "foreign content {foreign:?} leaked into SCRIPTED_ROOM_ID live SSE: {scripted_serialized}"
            );
        }
    }

    // `second_owner` on `PRIVATE_ALPHA_ROOM_ID` receives ONLY its own room's event,
    // never any of the 12 Night Wire events or the Scripted room event.
    let alpha_frames = alpha_sse
        .collect_domain_events(1, Duration::from_secs(5))
        .await
        .expect("receive alpha room event");
    assert_eq!(alpha_frames.len(), 1);
    assert_eq!(alpha_frames[0].id, Some(1));
    assert_eq!(alpha_frames[0].data["room_id"], PRIVATE_ALPHA_ROOM_ID);
    assert_eq!(
        alpha_frames[0].data["payload"]["summary"],
        PRIVATE_ALPHA_CANARY
    );
    let alpha_serialized = alpha_frames[0].data.to_string();
    assert!(!alpha_serialized.contains(SCRIPTED_PRIVATE_CANARY));
    assert!(!alpha_serialized.contains(NIGHT_WIRE_ROOM_ID));
    assert!(!alpha_serialized.contains(SCRIPTED_ROOM_ID));
    drop(scripted_sse);
    drop(alpha_sse);

    // 2. Unauthorized live & Last-Event-ID replay SSE requests fail closed with 403.
    for (client, forbidden_room, cursor) in [
        (&outsider, NIGHT_WIRE_ROOM_ID, None),
        (&outsider, NIGHT_WIRE_ROOM_ID, Some("0")),
        (&outsider, NIGHT_WIRE_ROOM_ID, Some("5")),
        (&second_owner, NIGHT_WIRE_ROOM_ID, Some("0")),
        (&second_bot, NIGHT_WIRE_ROOM_ID, Some("1")),
        (&second_bot, SCRIPTED_ROOM_ID, None),
        (&owner, PRIVATE_ALPHA_ROOM_ID, None),
        (&owner, PRIVATE_ALPHA_ROOM_ID, Some("0")),
        (&wire_bot, PRIVATE_ALPHA_ROOM_ID, Some("0")),
        (&wire_bot, SECONDARY_ROOM_ID, None),
    ] {
        let resp = client
            .open_sse_response(forbidden_room, cursor, true)
            .await
            .expect("unauthorized SSE attempt");
        let parsed = read_response_json(resp).await;
        assert_problem_refusal(
            "unauthorized SSE subscribe/replay",
            &parsed,
            StatusCode::FORBIDDEN,
            "forbidden",
            &[NIGHT_WIRE_ROOM_ID, PRIVATE_ALPHA_ROOM_ID],
        );
    }

    // Nonexistent room returns 404 Not Found.
    let ghost_sse = read_response_json(
        outsider
            .open_sse_response(NONEXISTENT_ROOM_ID, None, true)
            .await
            .expect("ghost SSE"),
    )
    .await;
    assert_problem_refusal(
        "nonexistent room SSE",
        &ghost_sse,
        StatusCode::NOT_FOUND,
        "room_not_found",
        &[],
    );

    // 3. Authorized Last-Event-ID replay stays strictly within the requested room.
    let mut wire_replay = wire_bot
        .open_sse_stream(NIGHT_WIRE_ROOM_ID, Some("10"))
        .await
        .expect("wire_bot replays Night Wire tail");
    let tail = wire_replay
        .collect_domain_events(2, Duration::from_secs(5))
        .await
        .expect("wire_bot receives seq 11..=12");
    assert_eq!(
        tail.iter().map(|frame| frame.id).collect::<Vec<_>>(),
        vec![Some(11), Some(12)]
    );
    for frame in &tail {
        assert_eq!(frame.data["room_id"], NIGHT_WIRE_ROOM_ID);
        assert_no_private_content("wire_bot Night Wire replay", &frame.data.to_string(), &[]);
    }
    drop(wire_replay);

    let mut second_bot_replay = second_bot
        .open_sse_stream(PRIVATE_ALPHA_ROOM_ID, Some("0"))
        .await
        .expect("second_bot replays private alpha");
    let alpha_replay = second_bot_replay
        .collect_domain_events(1, Duration::from_secs(5))
        .await
        .expect("second_bot receives alpha seq 1");
    assert_eq!(alpha_replay[0].id, Some(1));
    assert_eq!(alpha_replay[0].data["room_id"], PRIVATE_ALPHA_ROOM_ID);
    assert_eq!(
        alpha_replay[0].data["payload"]["summary"],
        PRIVATE_ALPHA_CANARY
    );
    drop(second_bot_replay);

    // 4. Lower-level `EventStore` and standalone deterministic `SseService` enforce
    //    the exact same authorization boundary directly against SQLite.
    let limits = ReplayLimits {
        event_cap: 100,
        byte_cap: 1024 * 1024,
    };
    let nw_room_id = RoomId::parse(NIGHT_WIRE_ROOM_ID).expect("room id");
    let alpha_room_id = RoomId::parse(PRIVATE_ALPHA_ROOM_ID).expect("alpha room id");
    let second_bot_id = SECOND_BOT_PRINCIPAL.principal_id().expect("second_bot id");
    let owner_id = OWNER_PRINCIPAL.principal_id().expect("owner id");

    assert!(matches!(
        harness
            .event_store()
            .replay(
                &second_bot_id,
                &nw_room_id,
                Some(ReplayCursor::Sequence(0)),
                limits
            )
            .await,
        Err(EventStoreError::Unauthorized)
    ));
    assert!(matches!(
        harness
            .event_store()
            .replay_page(&owner_id, &alpha_room_id, 0, 1, limits)
            .await,
        Err(EventStoreError::Unauthorized)
    ));

    let deterministic_sse = harness
        .configured_deterministic_sse_service()
        .expect("deterministic SSE service");
    assert!(matches!(
        deterministic_sse
            .subscribe(&second_bot_id, &nw_room_id, Some("0"))
            .await,
        Err(SubscribeError::Store(EventStoreError::Unauthorized))
    ));
    assert!(matches!(
        deterministic_sse
            .subscribe(&owner_id, &alpha_room_id, Some("0"))
            .await,
        Err(SubscribeError::Store(EventStoreError::Unauthorized))
    ));

    drop(owner);
    drop(collaborator);
    drop(outsider);
    drop(second_owner);
    drop(wire_bot);
    drop(second_bot);
    harness.shutdown().await.expect("shutdown SSE harness");
}

#[tokio::test]
async fn membership_revocation_immediately_terminates_active_sse_and_blocks_all_surfaces() {
    let mut fixture = multi_tenant_fixture();
    let harness = SyntheticQualificationHarness::boot(&fixture, HarnessConfig::default())
        .await
        .expect("boot revocation harness");

    let owner = harness
        .authenticated_client(OWNER_PRINCIPAL)
        .await
        .expect("owner");
    let collaborator = harness
        .authenticated_client(COLLABORATOR_PRINCIPAL)
        .await
        .expect("collaborator");
    let wire_bot = harness
        .authenticated_client(WIRE_BOT_PRINCIPAL)
        .await
        .expect("wire_bot");

    // 1. Pre-revocation baseline: collaborator & wire_bot are authorized on
    //    `NIGHT_WIRE_ROOM_ID` and `SCRIPTED_ROOM_ID`.
    let pref_set = collaborator
        .put_preferences(Some(NIGHT_WIRE_ROOM_ID), Some(0))
        .await
        .expect("collaborator selects Night Wire");
    assert_eq!(pref_set.status, StatusCode::OK);
    assert_eq!(pref_set.body["last_selected_status"], "available");

    assert_eq!(
        collaborator
            .get_room_snapshot(NIGHT_WIRE_ROOM_ID)
            .await
            .expect("collab snapshot")
            .status,
        StatusCode::OK
    );
    assert_eq!(
        wire_bot
            .get_room_snapshot(NIGHT_WIRE_ROOM_ID)
            .await
            .expect("wire_bot snapshot")
            .status,
        StatusCode::OK
    );

    let pre_tool = harness
        .invoke_tool(
            &mut fixture.tool_broker,
            ToolCallRequest {
                tool_name: "synthetic_book.read_positions".to_owned(),
                room_id: NIGHT_WIRE_ROOM_ID.to_owned(),
                actor_principal_id: WIRE_BOT_PRINCIPAL.principal_id.to_owned(),
                resource_id: "res_pre_revoke_tool_01".to_owned(),
                arguments: json!({"book_id": "book_synthetic_demo"}),
            },
        )
        .await
        .expect("wire_bot tool call allowed before revocation");
    assert!(pre_tool.authorized);

    // Open active live SSE streams for owner (control), collaborator and wire_bot.
    let mut owner_sse = owner
        .open_sse_stream(SCRIPTED_ROOM_ID, None)
        .await
        .expect("owner opens scripted SSE");
    let mut collab_sse = collaborator
        .open_sse_stream(SCRIPTED_ROOM_ID, None)
        .await
        .expect("collaborator opens scripted SSE");
    let mut wire_bot_sse = wire_bot
        .open_sse_stream(SCRIPTED_ROOM_ID, None)
        .await
        .expect("wire_bot opens scripted SSE");

    // Event #1 committed while all three are members -> all three receive seq 1.
    commit_room_contribution(
        &harness,
        ContributionFixture {
            room_id: SCRIPTED_ROOM_ID,
            actor: OWNER_PRINCIPAL,
            resource_id: "ctb_pre_revoke_01",
            event_id: "evt_pre_revoke.0001",
            idempotency_key: "pre-revoke:0001",
            title: "Pre-Revocation Dispatch",
            summary: "Visible to all current room members",
            occurred_at: "2026-01-15T14:31:00Z",
        },
    )
    .await;

    for (label, stream) in [
        ("owner", &mut owner_sse),
        ("collaborator", &mut collab_sse),
        ("wire_bot", &mut wire_bot_sse),
    ] {
        let frames = stream
            .collect_domain_events(1, Duration::from_secs(5))
            .await
            .unwrap_or_else(|err| panic!("{label} missed pre-revocation event: {err}"));
        assert_eq!(frames[0].id, Some(1));
    }

    // 2. Revoke membership in SQLite for BOTH collaborator (human) and wire_bot (bot),
    //    and notify the live SSE hub so active streams terminate immediately.
    let scripted_room_id = RoomId::parse(SCRIPTED_ROOM_ID).expect("scripted room id");
    let nw_room_id = RoomId::parse(NIGHT_WIRE_ROOM_ID).expect("night wire room id");
    let collab_id = COLLABORATOR_PRINCIPAL.principal_id().expect("collab id");
    let wire_bot_id = WIRE_BOT_PRINCIPAL.principal_id().expect("wire_bot id");

    for room_id in [NIGHT_WIRE_ROOM_ID, SCRIPTED_ROOM_ID] {
        for principal_id in [
            COLLABORATOR_PRINCIPAL.principal_id,
            WIRE_BOT_PRINCIPAL.principal_id,
        ] {
            sqlx::query("DELETE FROM room_members WHERE room_id = ? AND principal_id = ?")
                .bind(room_id)
                .bind(principal_id)
                .execute(harness.pool())
                .await
                .expect("revoke room membership");
        }
    }
    assert_eq!(
        harness
            .services()
            .sse()
            .authorization_changed(&scripted_room_id, &collab_id),
        1
    );
    assert_eq!(
        harness
            .services()
            .sse()
            .authorization_changed(&scripted_room_id, &wire_bot_id),
        1
    );

    // Commit confidential event #2 AFTER revocation.
    commit_room_contribution(
        &harness,
        ContributionFixture {
            room_id: SCRIPTED_ROOM_ID,
            actor: OWNER_PRINCIPAL,
            resource_id: "ctb_post_revoke_02",
            event_id: "evt_post_revoke.0002",
            idempotency_key: "post-revoke:0002",
            title: "Post-Revocation Confidential Update",
            summary: POST_REVOCATION_CANARY,
            occurred_at: "2026-01-15T14:32:00Z",
        },
    )
    .await;

    // Active revoked streams MUST receive a terminal `reset` frame (`authorization_changed`),
    // close immediately, and NEVER receive event #2 or `POST_REVOCATION_CANARY`.
    for (label, stream) in [
        ("revoked collaborator SSE", &mut collab_sse),
        ("revoked wire_bot SSE", &mut wire_bot_sse),
    ] {
        let reset = stream
            .next_frame(Duration::from_secs(5))
            .await
            .unwrap_or_else(|err| panic!("{label} did not emit reset frame: {err}"));
        assert_eq!(reset.id, None, "{label} reset frame must not carry an id");
        assert_eq!(reset.event, "reset");
        assert_eq!(reset.data["required"], true);
        assert_eq!(reset.data["reason"], "authorization_changed");
        assert_eq!(
            reset.data["snapshot_url"],
            "/api/v1/rooms/room_synthetic_scripted/snapshot"
        );
        assert_no_private_content(label, &reset.data.to_string(), &[]);

        // Subsequent read must observe stream closure (never event #2).
        let eof = stream.next_frame(Duration::from_secs(2)).await;
        assert!(
            matches!(eof, Err(HarnessError::Sse(_))),
            "{label} must close after terminal authorization_changed reset, got {eof:?}"
        );
    }

    // Owner's control stream remains live and receives post-revocation event #2 intact.
    let owner_post_frames = owner_sse
        .collect_domain_events(1, Duration::from_secs(5))
        .await
        .expect("owner receives post-revocation event");
    assert_eq!(owner_post_frames[0].id, Some(2));
    assert_eq!(
        owner_post_frames[0].data["payload"]["summary"],
        POST_REVOCATION_CANARY
    );
    drop(owner_sse);
    drop(collab_sse);
    drop(wire_bot_sse);

    // 3. Mid-replay revocation: bounded 1-event page replay rechecks authorization per page
    //    and terminates with `authorization_changed` before delivering page 2.
    commit_room_contribution(
        &harness,
        ContributionFixture {
            room_id: SECONDARY_ROOM_ID,
            actor: OWNER_PRINCIPAL,
            resource_id: "ctb_mid_replay_01",
            event_id: "evt_mid_replay.0001",
            idempotency_key: "mid-replay:0001",
            title: "Page One",
            summary: "Visible before mid-replay revocation",
            occurred_at: "2026-01-15T14:33:00Z",
        },
    )
    .await;
    commit_room_contribution(
        &harness,
        ContributionFixture {
            room_id: SECONDARY_ROOM_ID,
            actor: OWNER_PRINCIPAL,
            resource_id: "ctb_mid_replay_02",
            event_id: "evt_mid_replay.0002",
            idempotency_key: "mid-replay:0002",
            title: "Page Two",
            summary: POST_REVOCATION_CANARY,
            occurred_at: "2026-01-15T14:33:05Z",
        },
    )
    .await;

    let paged_sse = SseService::with_limits(
        harness.event_store().clone(),
        Duration::from_secs(30),
        Arc::new(FixedUtcClock::parse_rfc3339(DEFAULT_HEARTBEAT_TIMESTAMP).expect("fixed clock")),
        SseLimits {
            replay_event_cap: 1,
            replay_byte_cap: 1024 * 1024,
            subscriber_cap: 16,
        },
    );
    let secondary_room_id = RoomId::parse(SECONDARY_ROOM_ID).expect("secondary room id");
    let mut paged_stream = paged_sse
        .subscribe(&collab_id, &secondary_room_id, Some("0"))
        .await
        .expect("collaborator opens paged replay on secondary room");
    let page_one = tokio::time::timeout(Duration::from_secs(2), paged_stream.next_frame())
        .await
        .expect("page one arrives")
        .expect("page one frame");
    assert_eq!(page_one.id(), Some(1));

    // Revoke collaborator from SECONDARY_ROOM_ID before page 2 is fetched.
    sqlx::query("DELETE FROM room_members WHERE room_id = ? AND principal_id = ?")
        .bind(SECONDARY_ROOM_ID)
        .bind(COLLABORATOR_PRINCIPAL.principal_id)
        .execute(harness.pool())
        .await
        .expect("revoke collaborator from secondary room mid-replay");

    let page_two_reset = tokio::time::timeout(Duration::from_secs(2), paged_stream.next_frame())
        .await
        .expect("mid-replay reset arrives")
        .expect("mid-replay reset frame");
    assert_eq!(page_two_reset.id(), None);
    assert_eq!(page_two_reset.event(), "reset");
    assert_eq!(page_two_reset.data()["reason"], "authorization_changed");
    assert_no_private_content("mid-replay reset", &page_two_reset.data().to_string(), &[]);
    assert!(
        tokio::time::timeout(Duration::from_secs(2), paged_stream.next_frame())
            .await
            .expect("stream closes")
            .is_none(),
        "mid-replay revoked stream must terminate without delivering page 2"
    );
    drop(paged_stream);

    // 4. Every surface blocks both revoked principals immediately (REST, SSE, preferences,
    //    tool brokerage and direct store reads/writes).
    for (label, client, principal_id) in [
        ("revoked collaborator", &collaborator, &collab_id),
        ("revoked wire_bot", &wire_bot, &wire_bot_id),
    ] {
        // REST snapshot -> 404 Not Found.
        let snap = client
            .get_room_snapshot(NIGHT_WIRE_ROOM_ID)
            .await
            .expect("revoked snapshot");
        assert_problem_refusal(
            label,
            &snap,
            StatusCode::NOT_FOUND,
            "room_not_found",
            &["Night Wire"],
        );

        // REST submission -> 403 Forbidden.
        let submit = client
            .submit_night_wire(
                NIGHT_WIRE_ROOM_ID,
                NIGHT_WIRE_STARTER_PROMPT,
                "revoked-submit:0001",
                None,
            )
            .await
            .expect("revoked submission");
        assert_problem_refusal(label, &submit, StatusCode::FORBIDDEN, "forbidden", &[]);

        // SSE reconnect -> 403 Forbidden on both rooms.
        for room_id in [NIGHT_WIRE_ROOM_ID, SCRIPTED_ROOM_ID] {
            let sse_resp = read_response_json(
                client
                    .open_sse_response(room_id, Some("1"), true)
                    .await
                    .expect("revoked SSE reconnect"),
            )
            .await;
            assert_problem_refusal(label, &sse_resp, StatusCode::FORBIDDEN, "forbidden", &[]);
        }

        // PUT preferences -> 403 Forbidden.
        let pref_put = client
            .put_preferences(Some(NIGHT_WIRE_ROOM_ID), None)
            .await
            .expect("revoked preference write");
        assert_problem_refusal(label, &pref_put, StatusCode::FORBIDDEN, "forbidden", &[]);

        // Scripted tool brokerage -> Unauthorized (no invocation recorded).
        let tool_err = harness
            .invoke_tool(
                &mut fixture.tool_broker,
                ToolCallRequest {
                    tool_name: "mandate_policy.check_caps".to_owned(),
                    room_id: NIGHT_WIRE_ROOM_ID.to_owned(),
                    actor_principal_id: principal_id.as_str().to_owned(),
                    resource_id: "res_revoked_tool_02".to_owned(),
                    arguments: json!({"mandate_id": "mandate_demo_v1"}),
                },
            )
            .await
            .expect_err("revoked tool call must be refused");
        assert!(matches!(
            tool_err,
            HarnessError::ToolBroker(ToolBrokerError::Unauthorized(_))
        ));

        // AtomicMutationStore reads and writes -> ActorNotRoomMember.
        assert!(matches!(
            harness
                .mutations()
                .authorized_room_snapshot(&scripted_room_id, principal_id)
                .await,
            Err(MutationError::ActorNotRoomMember)
        ));
        assert!(matches!(
            harness
                .mutations()
                .authorized_room_resources(&scripted_room_id, principal_id)
                .await,
            Err(MutationError::ActorNotRoomMember)
        ));
        assert!(matches!(
            harness
                .mutations()
                .authorized_room_metadata(&nw_room_id, principal_id)
                .await,
            Err(MutationError::ActorNotRoomMember)
        ));
        assert!(matches!(
            harness
                .mutations()
                .authorized_room_revision(&nw_room_id, principal_id)
                .await,
            Err(MutationError::ActorNotRoomMember)
        ));

        let revoked_event = NewEvent::new(
            EventId::parse(format!("evt_revoked_upd.{}", principal_id.as_str()))
                .expect("revoked update event id"),
            "contribution.created",
            json!({
                "contribution_id": "ctb_pre_revoke_01",
                "order": 2,
                "author": {
                    "principal_id": principal_id.as_str(),
                    "kind": if principal_id.as_str() == WIRE_BOT_PRINCIPAL.principal_id { "bot" } else { "human" },
                    "display_name": "Revoked Actor"
                },
                "contribution_kind": "dispatch",
                "title": "Revoked Write Attempt",
                "summary": "Must be rejected before commit",
                "status": "filed",
                "stance": "neutral"
            })
            .to_string(),
            "2026-01-15T14:34:00Z",
        )
        .expect("valid update event");
        let revoked_update = UpdateResourceMutation {
            actor_principal_id: principal_id.clone(),
            room_id: scripted_room_id.clone(),
            resource_id: ResourceId::parse("ctb_pre_revoke_01").expect("resource id"),
            expected_room_revision: None,
            final_room_revision_json_pointer: None,
            state_json: json!({"kind": "tampered"}).to_string(),
            occurred_at: "2026-01-15T14:34:00Z".to_owned(),
            events: vec![revoked_event.clone()],
        };
        assert!(matches!(
            harness.mutations().update_resource(revoked_update).await,
            Err(MutationError::ActorNotRoomMember)
        ));

        let revoked_create_resource = format!("ctb_revoked_new_{}", principal_id.as_str());
        let revoked_create_event = NewEvent::new(
            EventId::parse(format!("evt_revoked_new.{}", principal_id.as_str()))
                .expect("revoked create event id"),
            "contribution.created",
            json!({
                "contribution_id": revoked_create_resource,
                "order": 3,
                "author": {
                    "principal_id": principal_id.as_str(),
                    "kind": if principal_id.as_str() == WIRE_BOT_PRINCIPAL.principal_id { "bot" } else { "human" },
                    "display_name": "Revoked Actor"
                },
                "contribution_kind": "dispatch",
                "title": "Revoked Create Attempt",
                "summary": "Must be rejected before commit",
                "status": "filed",
                "stance": "neutral"
            })
            .to_string(),
            "2026-01-15T14:34:05Z",
        )
        .expect("valid create event");
        let revoked_create = CreateResourceMutation {
            actor_principal_id: principal_id.clone(),
            operation: "isolation.revoked_create".to_owned(),
            idempotency_key: IdempotencyKey::parse(format!(
                "revoked-create:{}",
                principal_id.as_str()
            ))
            .expect("idempotency key"),
            request_fingerprint: RequestFingerprint::from_bytes("revoked-create"),
            room_id: scripted_room_id.clone(),
            resource_id: ResourceId::parse(&revoked_create_resource).expect("resource id"),
            expected_room_revision: None,
            unmatchable_expected_room_revision: None,
            final_room_revision_json_pointer: None,
            state_json: json!({"kind": "tampered"}).to_string(),
            occurred_at: "2026-01-15T14:34:05Z".to_owned(),
            events: vec![revoked_create_event],
        };
        assert!(matches!(
            harness.mutations().create_resource(revoked_create).await,
            Err(MutationError::ActorNotRoomMember)
        ));
    }

    // Collaborator's previously saved preference now reports safe `unavailable` status
    // with the generic notice and zero room title or content disclosure.
    let collab_prefs = collaborator
        .get_preferences()
        .await
        .expect("collaborator reads preferences after revocation");
    assert_eq!(collab_prefs.status, StatusCode::OK);
    assert_eq!(
        collab_prefs.body["last_selected_room_id"],
        NIGHT_WIRE_ROOM_ID
    );
    assert_eq!(collab_prefs.body["last_selected_status"], "unavailable");
    assert_eq!(
        collab_prefs.body["unavailable_notice"],
        "The previously selected room is unavailable."
    );
    assert_no_private_content(
        "post-revocation preferences",
        &collab_prefs.body.to_string(),
        &["Night Wire"],
    );

    // Denied tool invocations did not execute or consume scripted IDs/timestamps.
    assert_eq!(fixture.tool_broker.invocations().len(), 1);

    // SQLite trigger guarantees owner membership cannot be stripped out from under the room.
    let owner_delete_err =
        sqlx::query("DELETE FROM room_members WHERE room_id = ? AND principal_id = ?")
            .bind(NIGHT_WIRE_ROOM_ID)
            .bind(OWNER_PRINCIPAL.principal_id)
            .execute(harness.pool())
            .await
            .expect_err("room owner membership delete must be blocked by SQLite trigger");
    assert!(
        owner_delete_err
            .to_string()
            .contains("room owner membership cannot be removed")
    );

    drop(owner);
    drop(collaborator);
    drop(wire_bot);
    harness
        .shutdown()
        .await
        .expect("shutdown revocation harness");
}

#[tokio::test]
async fn bot_identities_enforce_domain_storage_context_memory_and_tool_brokerage_isolation() {
    let fixture = multi_tenant_fixture();
    let harness = SyntheticQualificationHarness::boot(&fixture, HarnessConfig::default())
        .await
        .expect("boot bot isolation harness");

    // 1. Domain-level private memory & room context isolation across human & bot principals.
    let owner_domain = OWNER_PRINCIPAL.domain_principal().expect("owner domain");
    let second_owner_domain = SECOND_OWNER_PRINCIPAL
        .domain_principal()
        .expect("second_owner domain");
    let wire_bot_domain = WIRE_BOT_PRINCIPAL
        .domain_principal()
        .expect("wire_bot domain");
    let risk_bot_domain = RISK_BOT_PRINCIPAL
        .domain_principal()
        .expect("risk_bot domain");
    let second_bot_domain = SECOND_BOT_PRINCIPAL
        .domain_principal()
        .expect("second_bot domain");

    let night_wire_room = Room::new(
        RoomId::parse(NIGHT_WIRE_ROOM_ID).expect("nw id"),
        &owner_domain,
        vec![wire_bot_domain.id().clone(), risk_bot_domain.id().clone()],
    )
    .expect("night wire domain room");
    let alpha_room = Room::new(
        RoomId::parse(PRIVATE_ALPHA_ROOM_ID).expect("alpha id"),
        &second_owner_domain,
        vec![second_bot_domain.id().clone()],
    )
    .expect("alpha domain room");

    // Bot principals can never own a room (domain rule + SQLite trigger).
    assert_eq!(
        Room::new(
            RoomId::parse("room_bot_owned").expect("room id"),
            &wire_bot_domain,
            vec![],
        ),
        Err(RoomError::BotOwnerNotAllowed)
    );
    let sqlite_bot_owner = sqlx::query(
        "INSERT INTO rooms (id, owner_principal_id, title, created_at) \
         VALUES ('room_bot_owned', ?, 'Forbidden Bot Room', '2026-01-15T14:30:00Z')",
    )
    .bind(WIRE_BOT_PRINCIPAL.principal_id)
    .execute(harness.pool())
    .await
    .expect_err("SQLite trigger must reject bot as room owner");
    assert!(
        sqlite_bot_owner
            .to_string()
            .contains("room owner must be a human principal")
    );

    // SQLite trigger prevents a bot principal from escalating its `kind` to `human`.
    let escalate_err = sqlx::query("UPDATE principals SET kind = 'human' WHERE id = ?")
        .bind(WIRE_BOT_PRINCIPAL.principal_id)
        .execute(harness.pool())
        .await
        .expect_err("SQLite trigger must reject bot-to-human kind mutation");
    assert!(
        escalate_err
            .to_string()
            .contains("principal kind is immutable")
    );

    // Personal memory isolation: bots cannot read, snapshot, mutate or inspect event history
    // of human private memory (even their owning human's private memory) or another bot's memory.
    let owner_memory = Resource::new(
        ResourceId::parse("mem_owner_private_01").expect("mem id"),
        ResourceScope::Private {
            owner: owner_domain.id().clone(),
        },
    );
    let second_owner_memory = Resource::new(
        ResourceId::parse("mem_second_owner_private_01").expect("mem id"),
        ResourceScope::Private {
            owner: second_owner_domain.id().clone(),
        },
    );
    let wire_bot_memory = Resource::new(
        ResourceId::parse("mem_wire_bot_private_01").expect("mem id"),
        ResourceScope::Private {
            owner: wire_bot_domain.id().clone(),
        },
    );

    for action in [
        AccessAction::Read,
        AccessAction::Mutate,
        AccessAction::Snapshot,
        AccessAction::EventHistory,
    ] {
        // Owner can access own private memory, never second_owner's or wire_bot's.
        assert!(authorize_resource_in_room(&owner_domain, &owner_memory, None, action).is_ok());
        assert!(matches!(
            authorize_resource_in_room(&owner_domain, &second_owner_memory, None, action),
            Err(AuthorizationError::PrivateResourceDenied { .. })
        ));
        // Bots cannot touch either human's private memory even when passing a shared room.
        for bot in [&wire_bot_domain, &risk_bot_domain, &second_bot_domain] {
            assert!(matches!(
                authorize_resource_in_room(bot, &owner_memory, Some(&night_wire_room), action),
                Err(AuthorizationError::PrivateResourceDenied { .. })
            ));
            assert!(matches!(
                authorize_resource_in_room(bot, &second_owner_memory, Some(&alpha_room), action),
                Err(AuthorizationError::PrivateResourceDenied { .. })
            ));
        }
        // Other bots cannot read or mutate wire_bot's private memory.
        for other_bot in [&risk_bot_domain, &second_bot_domain] {
            assert!(matches!(
                authorize_resource_in_room(
                    other_bot,
                    &wire_bot_memory,
                    Some(&night_wire_room),
                    action
                ),
                Err(AuthorizationError::PrivateResourceDenied { .. })
            ));
        }
    }

    // A bot may read/snapshot its own private memory, but is strictly barred from mutating it.
    assert!(
        authorize_resource_in_room(&wire_bot_domain, &wire_bot_memory, None, AccessAction::Read)
            .is_ok()
    );
    assert!(read_snapshot(&wire_bot_domain, &wire_bot_memory, None).is_ok());
    assert!(matches!(
        authorize_resource_in_room(
            &wire_bot_domain,
            &wire_bot_memory,
            None,
            AccessAction::Mutate
        ),
        Err(AuthorizationError::BotMutationDenied { .. })
    ));

    // Room-scoped context resources cannot be read across rooms or without room context.
    let alpha_context = Resource::new(
        ResourceId::parse("ctx_alpha_brief_01").expect("ctx id"),
        ResourceScope::Room {
            room_id: alpha_room.id().clone(),
        },
    );
    let nw_context = Resource::new(
        ResourceId::parse("ctx_nw_brief_01").expect("ctx id"),
        ResourceScope::Room {
            room_id: night_wire_room.id().clone(),
        },
    );
    assert!(read_snapshot(&second_bot_domain, &alpha_context, Some(&alpha_room)).is_ok());
    assert!(matches!(
        read_snapshot(&wire_bot_domain, &alpha_context, Some(&alpha_room)),
        Err(AuthorizationError::RoomScopeDenied { .. })
    ));
    assert!(matches!(
        read_snapshot(&wire_bot_domain, &alpha_context, Some(&night_wire_room)),
        Err(AuthorizationError::RoomScopeDenied { .. })
    ));
    assert!(matches!(
        read_snapshot(&second_bot_domain, &nw_context, Some(&night_wire_room)),
        Err(AuthorizationError::RoomScopeDenied { .. })
    ));
    assert!(matches!(
        read_snapshot(&wire_bot_domain, &nw_context, None),
        Err(AuthorizationError::RoomScopeDenied { .. })
    ));
    assert!(matches!(
        authorize_room(&second_bot_domain, &night_wire_room, AccessAction::Read),
        Err(AuthorizationError::RoomScopeDenied { .. })
    ));

    // 2. Context assembly & store-backed resource isolation across rooms.
    commit_room_contribution(
        &harness,
        ContributionFixture {
            room_id: SCRIPTED_ROOM_ID,
            actor: WIRE_BOT_PRINCIPAL,
            resource_id: "ctb_ctx_scripted_01",
            event_id: "evt_ctx_scripted.0001",
            idempotency_key: "ctx-scripted:0001",
            title: "Wire Bot Context",
            summary: SCRIPTED_PRIVATE_CANARY,
            occurred_at: "2026-01-15T14:35:00Z",
        },
    )
    .await;
    commit_room_contribution(
        &harness,
        ContributionFixture {
            room_id: PRIVATE_ALPHA_ROOM_ID,
            actor: SECOND_BOT_PRINCIPAL,
            resource_id: "ctb_ctx_alpha_01",
            event_id: "evt_ctx_alpha.0001",
            idempotency_key: "ctx-alpha:0001",
            title: PRIVATE_ALPHA_TITLE,
            summary: PRIVATE_ALPHA_CANARY,
            occurred_at: "2026-01-15T14:35:05Z",
        },
    )
    .await;

    // SQLite trigger prevents reparenting a resource into another room or private owner.
    let reparent_err = sqlx::query("UPDATE resources SET room_id = ? WHERE id = ?")
        .bind(SCRIPTED_ROOM_ID)
        .bind("ctb_ctx_alpha_01")
        .execute(harness.pool())
        .await
        .expect_err("SQLite trigger must prevent cross-room resource reparenting");
    assert!(
        reparent_err
            .to_string()
            .contains("resource ownership or room scope is immutable")
    );

    let scripted_room_id = RoomId::parse(SCRIPTED_ROOM_ID).expect("scripted id");
    let alpha_room_id = RoomId::parse(PRIVATE_ALPHA_ROOM_ID).expect("alpha id");

    let wire_context = harness
        .mutations()
        .authorized_room_snapshot(&scripted_room_id, wire_bot_domain.id())
        .await
        .expect("wire_bot reads authorized scripted context");
    assert_eq!(wire_context.resources().len(), 1);
    assert_eq!(
        wire_context.resources()[0].resource_id().as_str(),
        "ctb_ctx_scripted_01"
    );
    assert!(
        !wire_context.resources()[0]
            .state_json()
            .contains(PRIVATE_ALPHA_CANARY)
    );
    assert!(matches!(
        harness
            .mutations()
            .authorized_room_snapshot(&alpha_room_id, wire_bot_domain.id())
            .await,
        Err(MutationError::ActorNotRoomMember)
    ));

    let second_bot_context = harness
        .mutations()
        .authorized_room_snapshot(&alpha_room_id, second_bot_domain.id())
        .await
        .expect("second_bot reads authorized alpha context");
    assert_eq!(second_bot_context.resources().len(), 1);
    assert_eq!(
        second_bot_context.resources()[0].resource_id().as_str(),
        "ctb_ctx_alpha_01"
    );
    assert!(
        !second_bot_context.resources()[0]
            .state_json()
            .contains(SCRIPTED_PRIVATE_CANARY)
    );
    assert!(matches!(
        harness
            .mutations()
            .authorized_room_snapshot(&scripted_room_id, second_bot_domain.id())
            .await,
        Err(MutationError::ActorNotRoomMember)
    ));

    // `SyntheticRuntime` refuses execution when a foreign bot attempts to write into a room.
    let unauthorized_plan = SyntheticPlan {
        room_id: SCRIPTED_ROOM_ID.to_owned(),
        actor_principal_id: SECOND_BOT_PRINCIPAL.principal_id.to_owned(),
        jobs: vec![SyntheticJob {
            key: "foreign_bot_write".to_owned(),
            event_type: SyntheticEventType::ContributionCreated,
        }],
    };
    let runtime_err = harness
        .run_scripted_runtime(
            unauthorized_plan,
            ScriptedClock::new(["2026-01-15T14:36:00Z", "2026-01-15T14:36:01Z"]),
            ScriptedIdentifiers::new(
                ["ctb_foreign_bot_01"],
                ["evt_foreign_bot.0001"],
                ["foreign-bot-key:0001"],
            ),
            ScriptedScheduler::new(["foreign_bot_write"]),
            ScriptedAdapter::new([(
                "foreign_bot_write",
                json!({
                    "order": 2,
                    "author": {
                        "principal_id": SECOND_BOT_PRINCIPAL.principal_id,
                        "kind": "bot",
                        "display_name": SECOND_BOT_PRINCIPAL.display_name
                    },
                    "contribution_kind": "dispatch",
                    "title": "Unauthorized Bot Write",
                    "summary": "Must never persist",
                    "status": "filed",
                    "stance": "neutral"
                }),
            )]),
        )
        .await
        .expect_err("foreign bot SyntheticRuntime execution must be rejected");
    assert!(matches!(
        runtime_err,
        HarnessError::Runtime(SyntheticError::Persistence(
            MutationError::ActorNotRoomMember
        ))
    ));
    assert_eq!(
        harness
            .durable_event_envelopes(SCRIPTED_ROOM_ID)
            .await
            .expect("scripted events after denied runtime")
            .len(),
        1,
        "denied SyntheticRuntime batch must roll back cleanly with zero persisted events"
    );

    // 3. Scripted tool brokerage / service invocation isolation across bots and rooms.
    let mut broker = ScriptedToolBroker::new(
        [
            (
                "synthetic_book.read_positions",
                json!({
                    "holdings_canary": BOT_TOOL_PRIVATE_CANARY,
                    "synthetic": true
                }),
            ),
            (
                "alpha_desk.read_book",
                json!({
                    "alpha_canary": PRIVATE_ALPHA_CANARY,
                    "synthetic": true
                }),
            ),
        ],
        ["tool_iso_0001", "tool_iso_0002"],
        ["2026-01-15T14:37:00Z", "2026-01-15T14:37:10Z"],
    )
    .expect("construct isolated scripted tool broker");

    // Authorized wire_bot tool call in Night Wire succeeds.
    let ok_wire = harness
        .invoke_tool(
            &mut broker,
            ToolCallRequest {
                tool_name: "synthetic_book.read_positions".to_owned(),
                room_id: NIGHT_WIRE_ROOM_ID.to_owned(),
                actor_principal_id: WIRE_BOT_PRINCIPAL.principal_id.to_owned(),
                resource_id: "res_tool_nw_01".to_owned(),
                arguments: json!({"book_id": "book_synthetic_demo"}),
            },
        )
        .await
        .expect("authorized wire_bot tool call");
    assert!(ok_wire.authorized);
    assert_eq!(ok_wire.invocation_id, "tool_iso_0001");

    // Unauthorized cross-room, cross-bot and unknown-principal tool calls all fail closed
    // without executing, recording an invocation or leaking tool response payloads.
    for (actor_id, target_room, tool_name) in [
        (
            SECOND_BOT_PRINCIPAL.principal_id,
            NIGHT_WIRE_ROOM_ID,
            "synthetic_book.read_positions",
        ),
        (
            WIRE_BOT_PRINCIPAL.principal_id,
            PRIVATE_ALPHA_ROOM_ID,
            "alpha_desk.read_book",
        ),
        (
            WIRE_BOT_PRINCIPAL.principal_id,
            SECONDARY_ROOM_ID,
            "synthetic_book.read_positions",
        ),
        (
            RISK_BOT_PRINCIPAL.principal_id,
            SCRIPTED_ROOM_ID,
            "synthetic_book.read_positions",
        ),
        (
            "prn_unregistered_bot",
            NIGHT_WIRE_ROOM_ID,
            "synthetic_book.read_positions",
        ),
    ] {
        let err = harness
            .invoke_tool(
                &mut broker,
                ToolCallRequest {
                    tool_name: tool_name.to_owned(),
                    room_id: target_room.to_owned(),
                    actor_principal_id: actor_id.to_owned(),
                    resource_id: "res_tool_denied_01".to_owned(),
                    arguments: json!({"probe": "denied"}),
                },
            )
            .await
            .expect_err("unauthorized tool invocation must fail closed");
        assert!(matches!(
            err,
            HarnessError::ToolBroker(ToolBrokerError::Unauthorized(_))
        ));
        assert_no_private_content("denied tool error", &err.to_string(), &[]);
    }

    // Direct broker spoof checks: mismatched actor or mismatched room scope fails closed.
    let spoofed_actor_err = broker
        .invoke(
            &second_bot_domain,
            &night_wire_room,
            ToolCallRequest {
                tool_name: "synthetic_book.read_positions".to_owned(),
                room_id: NIGHT_WIRE_ROOM_ID.to_owned(),
                actor_principal_id: WIRE_BOT_PRINCIPAL.principal_id.to_owned(),
                resource_id: "res_tool_spoof_actor".to_owned(),
                arguments: json!({}),
            },
        )
        .expect_err("spoofed actor_principal_id must fail closed");
    assert!(matches!(
        spoofed_actor_err,
        ToolBrokerError::InvalidRequest(_)
    ));

    let spoofed_room_err = broker
        .invoke(
            &second_bot_domain,
            &alpha_room,
            ToolCallRequest {
                tool_name: "alpha_desk.read_book".to_owned(),
                room_id: NIGHT_WIRE_ROOM_ID.to_owned(),
                actor_principal_id: SECOND_BOT_PRINCIPAL.principal_id.to_owned(),
                resource_id: "res_tool_spoof_room".to_owned(),
                arguments: json!({}),
            },
        )
        .expect_err("mismatched room scope must fail closed");
    assert!(matches!(spoofed_room_err, ToolBrokerError::Unauthorized(_)));
    assert_eq!(
        broker.invocations().len(),
        1,
        "denied/spoofed tool invocations must not record entries or consume scripted tokens"
    );

    // Final authorized second_bot call in `room_private_alpha` consumes the second slot cleanly.
    let ok_alpha = harness
        .invoke_tool(
            &mut broker,
            ToolCallRequest {
                tool_name: "alpha_desk.read_book".to_owned(),
                room_id: PRIVATE_ALPHA_ROOM_ID.to_owned(),
                actor_principal_id: SECOND_BOT_PRINCIPAL.principal_id.to_owned(),
                resource_id: "res_tool_alpha_02".to_owned(),
                arguments: json!({"book_id": "book_alpha_demo"}),
            },
        )
        .await
        .expect("authorized second_bot tool call in alpha room");
    assert_eq!(ok_alpha.invocation_id, "tool_iso_0002");
    broker
        .ensure_consumed()
        .expect("all scripted tool slots consumed exclusively by authorized calls");

    // 4. Bot HTTP surface scoping: `RISK_BOT_PRINCIPAL` is only a member of Night Wire
    //    and is refused REST snapshot, SSE and preference access on every other room.
    let risk_bot = harness
        .authenticated_client(RISK_BOT_PRINCIPAL)
        .await
        .expect("authenticate risk_bot");
    assert_eq!(
        risk_bot
            .get_room_snapshot(NIGHT_WIRE_ROOM_ID)
            .await
            .expect("risk_bot Night Wire snapshot")
            .status,
        StatusCode::OK
    );
    for forbidden_room in [SCRIPTED_ROOM_ID, SECONDARY_ROOM_ID, PRIVATE_ALPHA_ROOM_ID] {
        let denied_snap = risk_bot
            .get_room_snapshot(forbidden_room)
            .await
            .expect("risk_bot forbidden snapshot");
        assert_problem_refusal(
            "risk_bot cross-room snapshot",
            &denied_snap,
            StatusCode::NOT_FOUND,
            "room_not_found",
            &[],
        );
        let denied_sse = read_response_json(
            risk_bot
                .open_sse_response(forbidden_room, None, true)
                .await
                .expect("risk_bot forbidden SSE"),
        )
        .await;
        assert_problem_refusal(
            "risk_bot cross-room SSE",
            &denied_sse,
            StatusCode::FORBIDDEN,
            "forbidden",
            &[],
        );
    }
    drop(risk_bot);

    harness.shutdown().await.expect("shutdown bot harness");
}

#[tokio::test]
async fn caching_diagnostics_snapshot_scope_and_scenarios_prevent_private_content_disclosure() {
    let fixture = multi_tenant_fixture();
    let harness = SyntheticQualificationHarness::boot(&fixture, HarnessConfig::default())
        .await
        .expect("boot cache & diagnostics harness");

    let owner = harness
        .authenticated_client(OWNER_PRINCIPAL)
        .await
        .expect("owner");
    let outsider = harness
        .authenticated_client(OUTSIDER_PRINCIPAL)
        .await
        .expect("outsider");
    let second_owner = harness
        .authenticated_client(SECOND_OWNER_PRINCIPAL)
        .await
        .expect("second_owner");

    // Populate private room data and commit durable events.
    commit_room_contribution(
        &harness,
        ContributionFixture {
            room_id: PRIVATE_ALPHA_ROOM_ID,
            actor: SECOND_OWNER_PRINCIPAL,
            resource_id: "ctb_diag_alpha_01",
            event_id: "evt_diag_alpha.0001",
            idempotency_key: "diag-alpha:0001",
            title: PRIVATE_ALPHA_TITLE,
            summary: PRIVATE_ALPHA_CANARY,
            occurred_at: "2026-01-15T14:38:00Z",
        },
    )
    .await;

    // 1. Cross-room snapshot cache poisoning defense: if a cached `room_snapshots` row for
    //    `SECONDARY_ROOM_ID` contains an embedded `room_id` from `PRIVATE_ALPHA_ROOM_ID`,
    //    both `PreferenceStore::authorized_room_snapshot` and the HTTP endpoint fail closed
    //    without leaking ANY cached payload.
    let poisoned_snapshot = json!({
        "room": {
            "room_id": SECONDARY_ROOM_ID,
            "title": "Qualification Secondary Room",
            "revision": 4
        },
        "contributions": [
            {
                "room_id": PRIVATE_ALPHA_ROOM_ID,
                "summary": PRIVATE_ALPHA_CANARY
            }
        ]
    });
    sqlx::query(
        "INSERT OR REPLACE INTO room_snapshots (room_id, revision, snapshot_json, updated_at) \
         VALUES (?, 4, ?, '2026-01-15T14:38:10Z')",
    )
    .bind(SECONDARY_ROOM_ID)
    .bind(poisoned_snapshot.to_string())
    .execute(harness.pool())
    .await
    .expect("insert cross-room poisoned snapshot");

    let owner_id = OWNER_PRINCIPAL.principal_id().expect("owner id");
    let secondary_room_id = RoomId::parse(SECONDARY_ROOM_ID).expect("secondary room id");
    let store_err = harness
        .preferences()
        .authorized_room_snapshot(&owner_id, &secondary_room_id)
        .await
        .expect_err("cross-room poisoned cached snapshot must be rejected");
    assert!(matches!(store_err, PreferenceError::CorruptData(_)));
    assert_no_private_content("poisoned snapshot store error", &store_err.to_string(), &[]);

    let poisoned_http = owner
        .get_room_snapshot(SECONDARY_ROOM_ID)
        .await
        .expect("HTTP response for poisoned snapshot");
    assert_problem_refusal(
        "poisoned cached snapshot HTTP",
        &poisoned_http,
        StatusCode::SERVICE_UNAVAILABLE,
        "store_unavailable",
        &[],
    );

    // 2. Cache-Control: no-store and zero private content leakage on health, diagnostics,
    //    mode, and diagnostic_lines even after committing private room payloads.
    let owner_cookie_secret = owner
        .cookie()
        .and_then(|c| c.strip_prefix("tq_session="))
        .expect("owner cookie secret");
    let second_cookie_secret = second_owner
        .cookie()
        .and_then(|c| c.strip_prefix("tq_session="))
        .expect("second_owner cookie secret");

    let health_resp = outsider
        .request_json(Method::GET, "/api/v1/health", None, false)
        .await
        .unwrap_or_else(|err| panic!("GET /api/v1/health failed: {err}"));
    assert_eq!(
        health_resp.status,
        StatusCode::OK,
        "GET /api/v1/health must succeed unauthenticated"
    );
    assert_cache_control_no_store("/api/v1/health", &health_resp.headers);
    assert_no_private_content(
        "/api/v1/health",
        &health_resp.body.to_string(),
        &[
            owner_cookie_secret,
            second_cookie_secret,
            OWNER_PRINCIPAL.display_name,
            SECOND_OWNER_PRINCIPAL.display_name,
            PRIVATE_ALPHA_ROOM_ID,
        ],
    );

    for path in ["/api/v1/diagnostics", "/api/v1/mode"] {
        let resp = outsider
            .request_json(Method::GET, path, None, false)
            .await
            .unwrap_or_else(|err| panic!("GET {path} failed: {err}"));
        assert_eq!(
            resp.status,
            StatusCode::UNAUTHORIZED,
            "unauthenticated GET {path} must fail closed with 401"
        );
        assert_cache_control_no_store(path, &resp.headers);
        assert_no_private_content(
            path,
            &resp.body.to_string(),
            &[
                owner_cookie_secret,
                second_cookie_secret,
                OWNER_PRINCIPAL.display_name,
                SECOND_OWNER_PRINCIPAL.display_name,
                PRIVATE_ALPHA_ROOM_ID,
            ],
        );

        let authed_resp = owner
            .request_json(Method::GET, path, None, true)
            .await
            .unwrap_or_else(|err| panic!("authenticated GET {path} failed: {err}"));
        assert_eq!(
            authed_resp.status,
            StatusCode::OK,
            "authenticated GET {path} must succeed"
        );
        assert_cache_control_no_store(path, &authed_resp.headers);
        assert_no_private_content(
            path,
            &authed_resp.body.to_string(),
            &[
                owner_cookie_secret,
                second_cookie_secret,
                OWNER_PRINCIPAL.display_name,
                SECOND_OWNER_PRINCIPAL.display_name,
                PRIVATE_ALPHA_ROOM_ID,
            ],
        );
    }

    let diag_text = diagnostic_lines(harness.app_config(), &LiveDependencies::default()).join("\n");
    assert_no_private_content(
        "diagnostic_lines",
        &diag_text,
        &[
            owner_cookie_secret,
            second_cookie_secret,
            PRIVATE_ALPHA_ROOM_ID,
        ],
    );

    // Synthetic isolation invariant: live storage is never created or touched.
    assert!(
        !harness.live_store_path().exists(),
        "isolation verification must never create or touch the live store"
    );

    drop(owner);
    drop(outsider);
    drop(second_owner);
    harness
        .shutdown()
        .await
        .expect("shutdown cache & diagnostics harness");

    // 3. Declarative qualification scenario fails closed if a bot attempts a cross-room
    //    tool invocation outside its membership boundary (no canonical outcome produced).
    let mut cross_room_bot_scenario = QualificationScenario::load_file(night_wire_scenario_path())
        .expect("load baseline Night Wire scenario");
    cross_room_bot_scenario.inputs.tool_requests[1] = ToolCallRequest {
        tool_name: "mandate_policy.check_caps".to_owned(),
        room_id: SECONDARY_ROOM_ID.to_owned(),
        actor_principal_id: RISK_BOT_PRINCIPAL.principal_id.to_owned(),
        resource_id: "res_cross_room_bot_probe".to_owned(),
        arguments: json!({"mandate_id": "mandate_demo_v1"}),
    };
    let scenario_err = execute_scenario(&cross_room_bot_scenario)
        .await
        .expect_err("scenario with unauthorized cross-room bot tool call must fail closed");
    assert!(
        matches!(
            scenario_err,
            ScenarioError::Harness(HarnessError::ToolBroker(ToolBrokerError::Unauthorized(_)))
        ),
        "expected ToolBrokerError::Unauthorized from scenario execution, got: {scenario_err}"
    );
}
