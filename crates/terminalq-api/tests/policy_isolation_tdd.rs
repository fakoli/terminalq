use axum::extract::Extension;
use axum::http::header::{CACHE_CONTROL, COOKIE, HOST, ORIGIN, X_CONTENT_TYPE_OPTIONS};
use axum::http::{Method, Request, StatusCode};
use axum::middleware;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use http_body_util::BodyExt;
use serde_json::json;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};
use terminalq_api::auth::{AuthState, LOCAL_OWNER_PRINCIPAL_ID};
use terminalq_api::config::Mode;
use terminalq_api::errors::ForbiddenCode;
use terminalq_api::policy_guard::{
    AuthenticatedCaller, EnvironmentHygieneError, FilePermissionViolation, PolicyGuardState,
    enforce_authenticated_policy_guard, enforce_request_safety, policy_denial_to_response,
    redact_diagnostic_value, reject_global_env_path, serialize_redacted_audit,
    validate_loopback_bind_addr, verify_asset_free_of_auth_tokens, verify_private_dir_permissions,
    verify_private_file_permissions,
};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::Revision;
use terminalq_domain::policy::{
    OperationKind, PolicyAuditRecord, PolicyDenial, PolicyDenialReason, PolicyMode, PolicyOutcome,
    ProtectedSurface, contains_sensitive_marker,
};
use terminalq_domain::room::{ResourceId, RoomId};
use tower::ServiceExt;

async fn protected_read_handler(
    Extension(caller): Extension<AuthenticatedCaller>,
) -> impl IntoResponse {
    Json(json!({
        "principal_id": caller.caller.initiating_user_id().as_str(),
        "session_id": caller.session.session_id,
        "policy_revision": caller.audit.policy_revision.get(),
        "timestamp_epoch_ms": caller.audit.timestamp_epoch_ms,
    }))
}

async fn protected_write_handler(
    Extension(caller): Extension<AuthenticatedCaller>,
) -> impl IntoResponse {
    (
        StatusCode::CREATED,
        Json(json!({
            "principal_id": caller.caller.initiating_user_id().as_str(),
            "policy_revision": caller.audit.policy_revision.get(),
            "timestamp_epoch_ms": caller.audit.timestamp_epoch_ms,
        })),
    )
}

fn build_protected_app(guard_state: PolicyGuardState) -> Router {
    Router::new()
        .route("/api/v1/protected", get(protected_read_handler))
        .route("/api/v1/protected", post(protected_write_handler))
        .layer(middleware::from_fn_with_state(
            guard_state,
            enforce_authenticated_policy_guard,
        ))
}

async fn bootstrap_cookie(auth: &AuthState, secret: &str) -> String {
    let app = terminalq_api::routes::router(auth.clone())
        .layer(middleware::from_fn(enforce_request_safety));
    let req = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/session/bootstrap")
        .header(HOST, "127.0.0.1:7313")
        .header(ORIGIN, "http://127.0.0.1:7313")
        .header("content-type", "application/json")
        .body(axum::body::Body::from(
            json!({ "secret": secret }).to_string(),
        ))
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let set_cookie = resp
        .headers()
        .get("set-cookie")
        .expect("bootstrap must issue Set-Cookie")
        .to_str()
        .unwrap();
    set_cookie
        .split(';')
        .next()
        .expect("cookie pair")
        .to_owned()
}

fn assert_no_store_and_nosniff(headers: &axum::http::HeaderMap) {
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
}

#[tokio::test]
async fn policy_guard_enforces_loopback_host_origin_ipv6_and_security_headers() {
    let auth = AuthState::from_bootstrap_secret("bootstrap-secret-01", Mode::Synthetic);
    let cookie = bootstrap_cookie(&auth, "bootstrap-secret-01").await;
    let guard_state = PolicyGuardState::new(auth, Mode::Synthetic)
        .with_policy_revision(Revision::new(9).unwrap())
        .with_fixed_timestamp_epoch_ms(1_700_000_009_000);
    let app = build_protected_app(guard_state);

    // 1. Non-loopback Host is rejected with 403 forbidden_host + no-store + nosniff.
    let bad_host_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/v1/protected")
                .header(HOST, "evil.example.test:7313")
                .header(COOKIE, &cookie)
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_host_resp.status(), StatusCode::FORBIDDEN);
    assert_no_store_and_nosniff(bad_host_resp.headers());
    let bad_host_body = bad_host_resp
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes();
    let bad_host_json: serde_json::Value = serde_json::from_slice(&bad_host_body).unwrap();
    assert_eq!(bad_host_json["code"], "forbidden_host");

    // 2. Wildcard IPv6 Host [::]:7313 is rejected with 403 forbidden_host + no-store + nosniff.
    let bad_ipv6_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/v1/protected")
                .header(HOST, "[::]:7313")
                .header(COOKIE, &cookie)
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_ipv6_resp.status(), StatusCode::FORBIDDEN);
    assert_no_store_and_nosniff(bad_ipv6_resp.headers());

    // 3. Cross-origin Origin is rejected with 403 forbidden_origin + no-store + nosniff.
    let bad_origin_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/protected")
                .header(HOST, "127.0.0.1:7313")
                .header(ORIGIN, "http://attacker.example.test:7313")
                .header(COOKIE, &cookie)
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_origin_resp.status(), StatusCode::FORBIDDEN);
    assert_no_store_and_nosniff(bad_origin_resp.headers());
    let bad_origin_body = bad_origin_resp
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes();
    let bad_origin_json: serde_json::Value = serde_json::from_slice(&bad_origin_body).unwrap();
    assert_eq!(bad_origin_json["code"], "forbidden_origin");

    // 4. Missing Origin on state-changing POST is rejected with 403 forbidden_origin + nosniff.
    let missing_origin_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/protected")
                .header(HOST, "127.0.0.1:7313")
                .header(COOKIE, &cookie)
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(missing_origin_resp.status(), StatusCode::FORBIDDEN);
    assert_no_store_and_nosniff(missing_origin_resp.headers());

    // 5. Valid IPv4 loopback Host + matching Origin succeeds and records revision/timestamp.
    let ok_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/protected")
                .header(HOST, "127.0.0.1:7313")
                .header(ORIGIN, "http://127.0.0.1:7313")
                .header(COOKIE, &cookie)
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok_resp.status(), StatusCode::CREATED);
    assert_no_store_and_nosniff(ok_resp.headers());
    let ok_body = ok_resp.into_body().collect().await.unwrap().to_bytes();
    let ok_json: serde_json::Value = serde_json::from_slice(&ok_body).unwrap();
    assert_eq!(ok_json["principal_id"], LOCAL_OWNER_PRINCIPAL_ID);
    assert_eq!(ok_json["policy_revision"], 9);
    assert_eq!(ok_json["timestamp_epoch_ms"], 1_700_000_009_000_u64);

    // 6. Bracketed IPv6 loopback Host [::1]:7313 + matching Origin succeeds.
    let ipv6_ok_resp = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/protected")
                .header(HOST, "[::1]:7313")
                .header(ORIGIN, "http://[::1]:7313")
                .header(COOKIE, &cookie)
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ipv6_ok_resp.status(), StatusCode::CREATED);
    assert_no_store_and_nosniff(ipv6_ok_resp.headers());
}

#[tokio::test]
async fn policy_guard_rejects_unauthenticated_and_multi_header_spoofing_in_both_modes() {
    for mode in [Mode::Synthetic, Mode::Live] {
        let auth = AuthState::from_bootstrap_secret("bootstrap-secret-02", mode);
        let cookie = bootstrap_cookie(&auth, "bootstrap-secret-02").await;
        let guard_state =
            PolicyGuardState::new(auth, mode).with_policy_revision(Revision::new(4).unwrap());
        let app = build_protected_app(guard_state);

        // Unauthenticated loopback request with client-supplied X-User-Id must return 401.
        let unauth_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/api/v1/protected")
                    .header(HOST, "127.0.0.1:7313")
                    .header("x-user-id", LOCAL_OWNER_PRINCIPAL_ID)
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauth_resp.status(), StatusCode::UNAUTHORIZED);
        assert_no_store_and_nosniff(unauth_resp.headers());

        // Matching x-user-id combined with conflicting x-principal-id must still return 403.
        let spoof_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/api/v1/protected")
                    .header(HOST, "127.0.0.1:7313")
                    .header(COOKIE, &cookie)
                    .header("x-user-id", LOCAL_OWNER_PRINCIPAL_ID)
                    .header("x-principal-id", "prn_other_user")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(spoof_resp.status(), StatusCode::FORBIDDEN);
        assert_no_store_and_nosniff(spoof_resp.headers());

        // Valid authenticated request populates live non-zero wall-clock timestamp and revision.
        let ok_resp = app
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/api/v1/protected")
                    .header(HOST, "127.0.0.1:7313")
                    .header(COOKIE, &cookie)
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ok_resp.status(), StatusCode::OK);
        let body = ok_resp.into_body().collect().await.unwrap().to_bytes();
        let parsed: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(parsed["policy_revision"], 4);
        assert!(parsed["timestamp_epoch_ms"].as_u64().unwrap_or(0) > 0);
    }
}

#[tokio::test]
async fn policy_denial_response_never_leaks_restricted_content_or_previews() {
    let denial = PolicyDenial::new(
        PolicyDenialReason::CrossPrincipalAccessDenied,
        PolicyAuditRecord {
            outcome: PolicyOutcome::Deny,
            reason: Some(PolicyDenialReason::CrossPrincipalAccessDenied),
            mode: PolicyMode::Synthetic,
            surface: ProtectedSurface::Memory,
            operation: OperationKind::Read,
            principal_id: Some(PrincipalId::parse("prn_bob").unwrap()),
            acting_bot_id: None,
            room_id: None,
            originating_execution: None,
            object_id: Some(ResourceId::parse("mem_alice_private").unwrap()),
            destination_kind: None,
            policy_revision: Revision::new(5).unwrap(),
            timestamp_epoch_ms: 1_700_000_000_500,
        },
    );

    let response = policy_denial_to_response(&denial, "/api/v1/memories");
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_no_store_and_nosniff(response.headers());
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let text = String::from_utf8(body.to_vec()).unwrap();
    assert!(!text.contains("mem_alice_private"));
    assert!(!text.contains("prn_bob"));
    assert!(!contains_sensitive_marker(&text));
}

#[test]
fn loopback_bind_address_guard_rejects_wildcard_and_external_ips() {
    assert!(
        validate_loopback_bind_addr(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 7313)).is_ok()
    );
    assert!(
        validate_loopback_bind_addr(SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 7313)).is_ok()
    );
    assert_eq!(
        validate_loopback_bind_addr(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 7313)),
        Err(ForbiddenCode::ForbiddenHost)
    );
    assert_eq!(
        validate_loopback_bind_addr(SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 7313)),
        Err(ForbiddenCode::ForbiddenHost)
    );
    assert_eq!(
        validate_loopback_bind_addr(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10)),
            7313
        )),
        Err(ForbiddenCode::ForbiddenHost)
    );
}

#[test]
fn private_file_and_dir_permission_guards_enforce_0700_and_0600() {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("tq-policy-perm-{}-{nonce}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};

        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(verify_private_dir_permissions(&root).is_ok());

        let wide_dir = root.join("wide_dir");
        std::fs::create_dir(&wide_dir).unwrap();
        std::fs::set_permissions(&wide_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            verify_private_dir_permissions(&wide_dir),
            Err(FilePermissionViolation::InsecureMode {
                expected: 0o700,
                actual: 0o755,
            })
        );

        let private_file = root.join("privacy-journal.sqlite3");
        std::fs::write(&private_file, b"journal").unwrap();
        std::fs::set_permissions(&private_file, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(verify_private_file_permissions(&private_file).is_ok());

        let wide_file = root.join("wide.sqlite3");
        std::fs::write(&wide_file, b"wide").unwrap();
        std::fs::set_permissions(&wide_file, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(
            verify_private_file_permissions(&wide_file),
            Err(FilePermissionViolation::InsecureMode {
                expected: 0o600,
                actual: 0o644,
            })
        );

        let link_path = root.join("link.sqlite3");
        symlink(&private_file, &link_path).unwrap();
        assert_eq!(
            verify_private_file_permissions(&link_path),
            Err(FilePermissionViolation::SymlinkForbidden)
        );

        let hardlink_path = root.join("hardlink.sqlite3");
        std::fs::hard_link(&private_file, &hardlink_path).unwrap();
        assert_eq!(
            verify_private_file_permissions(&private_file),
            Err(FilePermissionViolation::HardLinkForbidden)
        );
    }

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn global_env_loading_and_embedded_asset_tokens_are_rejected_without_css_false_positives() {
    assert_eq!(
        reject_global_env_path(Path::new("/home/example/.env")),
        Err(EnvironmentHygieneError::GlobalEnvFileForbidden)
    );
    assert_eq!(
        reject_global_env_path(Path::new(".env.local")),
        Err(EnvironmentHygieneError::GlobalEnvFileForbidden)
    );
    assert!(reject_global_env_path(Path::new("/var/lib/terminalq/synthetic/config.toml")).is_ok());

    assert_eq!(
        verify_asset_free_of_auth_tokens("const h = 'Bearer sk-live-12345678';"),
        Err(EnvironmentHygieneError::EmbeddedAuthMaterialDetected)
    );
    assert_eq!(
        verify_asset_free_of_auth_tokens("const k = 'sk-proj123456';"),
        Err(EnvironmentHygieneError::EmbeddedAuthMaterialDetected)
    );
    assert_eq!(
        verify_asset_free_of_auth_tokens("document.cookie = 'tq_session=abc';"),
        Err(EnvironmentHygieneError::EmbeddedAuthMaterialDetected)
    );

    // Ordinary CSS and JS identifiers containing "sk-" must pass cleanly.
    assert!(
        verify_asset_free_of_auth_tokens(
            ".panel { mask-image: linear-gradient(black, transparent); } const cls = 'task-list';"
        )
        .is_ok()
    );
}

#[test]
fn redacted_audit_and_diagnostic_serialization_preserve_hyphenated_ids_and_strip_secrets() {
    let record = PolicyAuditRecord {
        outcome: PolicyOutcome::Allow,
        reason: None,
        mode: PolicyMode::Synthetic,
        surface: ProtectedSurface::Rest,
        operation: OperationKind::Read,
        principal_id: Some(PrincipalId::parse("prn_owner_human").unwrap()),
        acting_bot_id: None,
        room_id: Some(RoomId::parse("rm_desk-alpha").unwrap()),
        originating_execution: None,
        object_id: Some(ResourceId::parse("obj_task-1").unwrap()),
        destination_kind: Some("local"),
        policy_revision: Revision::new(3).unwrap(),
        timestamp_epoch_ms: 1_700_000_001_000,
    };

    let audit_json = serialize_redacted_audit(&record).expect("hyphenated IDs must serialize");
    assert_eq!(audit_json, record.to_redacted_json());
    assert!(!contains_sensitive_marker(&audit_json));
    let parsed: serde_json::Value = serde_json::from_str(&audit_json).unwrap();
    assert_eq!(parsed["outcome"], "allow");
    assert_eq!(parsed["room_id"], "rm_desk-alpha");
    assert_eq!(parsed["object_id"], "obj_task-1");

    let disclosure_denial_record = PolicyAuditRecord {
        outcome: PolicyOutcome::Deny,
        reason: Some(PolicyDenialReason::DisclosureAuthorizationRequired),
        ..record
    };
    let disclosure_json = serialize_redacted_audit(&disclosure_denial_record)
        .expect("disclosure denial audit JSON must serialize cleanly");
    assert!(disclosure_json.contains("disclosure_authorization_required"));

    let raw_diagnostic = json!({
        "status": "ok",
        "conversation_text": "Buy 500 shares of ACME tomorrow",
        "holdings": [{"symbol": "ACME", "shares": 500}],
        "nested": {
            "api_key": "sk-super-sensitive",
            "note": "Authorization: Bearer ghp_123456",
            "safe_count": 3
        }
    });
    let redacted = redact_diagnostic_value(&raw_diagnostic);
    assert_eq!(redacted["status"], "ok");
    assert_eq!(redacted["conversation_text"], "[redacted]");
    assert_eq!(redacted["holdings"], "[redacted]");
    assert_eq!(redacted["nested"]["api_key"], "[redacted]");
    assert_eq!(redacted["nested"]["note"], "[redacted]");
    assert_eq!(redacted["nested"]["safe_count"], 3);
    let serialized = redacted.to_string();
    assert!(!serialized.contains("ACME"));
    assert!(!serialized.contains("sk-super-sensitive"));
    assert!(!serialized.contains("ghp_123456"));
}
