#![forbid(unsafe_code)]

use axum::body::Body;
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, COOKIE, HOST, ORIGIN};
use axum::http::{HeaderMap, Request, StatusCode};
use axum::middleware;
use axum::response::IntoResponse;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::path::Path;
use terminalq_api::auth::AuthState;
use terminalq_api::config::Mode;
use terminalq_api::errors::{
    BootstrapUnauthorizedCode, CACHE_CONTROL_NO_STORE, ForbiddenCode, MAX_PROBLEM_TEXT_CHARS,
    MAX_PROBLEM_TITLE_CHARS, NotFoundCode, PROBLEM_FALLBACK_INSTANCE, PROBLEM_MEDIA_TYPE,
    PROBLEM_SAFE_DEFAULT_FIELD, PROBLEM_SAFE_DEFAULT_FIELD_CODE,
    PROBLEM_SAFE_DEFAULT_FIELD_MESSAGE, PROBLEM_SAFE_DETAIL_BOOTSTRAP_UNAUTHORIZED,
    PROBLEM_SAFE_DETAIL_FORBIDDEN, PROBLEM_SAFE_DETAIL_INTERNAL, PROBLEM_SAFE_DETAIL_NOT_FOUND,
    PROBLEM_SAFE_DETAIL_STALE_REVISION_CONFLICT, PROBLEM_SAFE_DETAIL_SUBMISSION_CONFLICT,
    PROBLEM_SAFE_DETAIL_UNAUTHORIZED, PROBLEM_SAFE_DETAIL_UNAVAILABLE,
    PROBLEM_SAFE_DETAIL_VALIDATION, PROBLEM_SAFE_TITLE_BOOTSTRAP_UNAUTHORIZED,
    PROBLEM_SAFE_TITLE_FORBIDDEN, PROBLEM_SAFE_TITLE_INTERNAL, PROBLEM_SAFE_TITLE_NOT_FOUND,
    PROBLEM_SAFE_TITLE_STALE_REVISION_CONFLICT, PROBLEM_SAFE_TITLE_SUBMISSION_CONFLICT,
    PROBLEM_SAFE_TITLE_UNAUTHORIZED, PROBLEM_SAFE_TITLE_UNAVAILABLE, PROBLEM_SAFE_TITLE_VALIDATION,
    PROBLEM_SAFE_TYPE_BOOTSTRAP_UNAUTHORIZED, PROBLEM_SAFE_TYPE_FORBIDDEN,
    PROBLEM_SAFE_TYPE_INTERNAL, PROBLEM_SAFE_TYPE_NOT_FOUND,
    PROBLEM_SAFE_TYPE_STALE_REVISION_CONFLICT, PROBLEM_SAFE_TYPE_SUBMISSION_CONFLICT,
    PROBLEM_SAFE_TYPE_UNAUTHORIZED, PROBLEM_SAFE_TYPE_UNAVAILABLE, PROBLEM_SAFE_TYPE_VALIDATION,
    ProblemContractError, ProblemDetails, ProblemFieldError, SubmissionConflictCode,
    is_safe_problem_text, is_valid_field_name, is_valid_problem_code, is_valid_problem_instance,
    safe_known_instance, sanitize_problem_instance,
};
use terminalq_api::routes;
use terminalq_store::preferences::PreferenceStore;
use tower::ServiceExt;

async fn read_response_json(response: axum::response::Response) -> (StatusCode, HeaderMap, Value) {
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("problem body must be readable")
        .to_bytes();
    let value: Value = serde_json::from_slice(&bytes).expect("problem body must be valid JSON");
    (status, headers, value)
}

fn assert_problem_headers(headers: &HeaderMap) {
    assert_eq!(
        headers
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
        Some(PROBLEM_MEDIA_TYPE),
        "failed response must advertise application/problem+json"
    );
    assert_eq!(
        headers
            .get(CACHE_CONTROL)
            .and_then(|value| value.to_str().ok()),
        Some(CACHE_CONTROL_NO_STORE),
        "failed response must advertise Cache-Control: no-store"
    );
}

#[tokio::test]
async fn all_nine_openapi_problem_variants_serialize_with_exact_contract_and_round_trip() {
    let validation_error =
        ProblemFieldError::new("prompt", "required", "prompt is required").expect("valid error");
    let second_error = ProblemFieldError::new(
        "idempotency_key",
        "invalid_format",
        "idempotency key is invalid",
    )
    .expect("valid second error");

    type ProblemCase<'a> = (
        ProblemDetails,
        StatusCode,
        &'a str,
        &'a str,
        &'a str,
        &'a str,
        &'a str,
        bool,
    );

    let cases: Vec<ProblemCase<'_>> = vec![
        (
            ProblemDetails::try_validation(
                "/api/v1/rooms/room_night_wire/submissions",
                vec![validation_error, second_error],
            )
            .expect("validation problem"),
            StatusCode::BAD_REQUEST,
            PROBLEM_SAFE_TYPE_VALIDATION,
            PROBLEM_SAFE_TITLE_VALIDATION,
            PROBLEM_SAFE_DETAIL_VALIDATION,
            "validation_error",
            "/api/v1/rooms/room_night_wire/submissions",
            true,
        ),
        (
            ProblemDetails::unauthorized("/api/v1/session"),
            StatusCode::UNAUTHORIZED,
            PROBLEM_SAFE_TYPE_UNAUTHORIZED,
            PROBLEM_SAFE_TITLE_UNAUTHORIZED,
            PROBLEM_SAFE_DETAIL_UNAUTHORIZED,
            "unauthorized",
            "/api/v1/session",
            false,
        ),
        (
            ProblemDetails::bootstrap_unauthorized(
                BootstrapUnauthorizedCode::Unauthorized,
                "/api/v1/session/bootstrap",
            ),
            StatusCode::UNAUTHORIZED,
            PROBLEM_SAFE_TYPE_BOOTSTRAP_UNAUTHORIZED,
            PROBLEM_SAFE_TITLE_BOOTSTRAP_UNAUTHORIZED,
            PROBLEM_SAFE_DETAIL_BOOTSTRAP_UNAUTHORIZED,
            "unauthorized",
            "/api/v1/session/bootstrap",
            false,
        ),
        (
            ProblemDetails::bootstrap_unauthorized(
                BootstrapUnauthorizedCode::InvalidBootstrapSecret,
                "/api/v1/session/bootstrap",
            ),
            StatusCode::UNAUTHORIZED,
            PROBLEM_SAFE_TYPE_BOOTSTRAP_UNAUTHORIZED,
            PROBLEM_SAFE_TITLE_BOOTSTRAP_UNAUTHORIZED,
            PROBLEM_SAFE_DETAIL_BOOTSTRAP_UNAUTHORIZED,
            "invalid_bootstrap_secret",
            "/api/v1/session/bootstrap",
            false,
        ),
        (
            ProblemDetails::forbidden(ForbiddenCode::ForbiddenHost, "/api/v1/rooms"),
            StatusCode::FORBIDDEN,
            PROBLEM_SAFE_TYPE_FORBIDDEN,
            PROBLEM_SAFE_TITLE_FORBIDDEN,
            PROBLEM_SAFE_DETAIL_FORBIDDEN,
            "forbidden_host",
            "/api/v1/rooms",
            false,
        ),
        (
            ProblemDetails::forbidden(ForbiddenCode::ForbiddenOrigin, "/api/v1/preferences"),
            StatusCode::FORBIDDEN,
            PROBLEM_SAFE_TYPE_FORBIDDEN,
            PROBLEM_SAFE_TITLE_FORBIDDEN,
            PROBLEM_SAFE_DETAIL_FORBIDDEN,
            "forbidden_origin",
            "/api/v1/preferences",
            false,
        ),
        (
            ProblemDetails::forbidden(
                ForbiddenCode::Forbidden,
                "/api/v1/rooms/room_night_wire/snapshot",
            ),
            StatusCode::FORBIDDEN,
            PROBLEM_SAFE_TYPE_FORBIDDEN,
            PROBLEM_SAFE_TITLE_FORBIDDEN,
            PROBLEM_SAFE_DETAIL_FORBIDDEN,
            "forbidden",
            "/api/v1/rooms/room_night_wire/snapshot",
            false,
        ),
        (
            ProblemDetails::not_found(
                NotFoundCode::RoomNotFound,
                "/api/v1/rooms/room_night_wire/snapshot",
            ),
            StatusCode::NOT_FOUND,
            PROBLEM_SAFE_TYPE_NOT_FOUND,
            PROBLEM_SAFE_TITLE_NOT_FOUND,
            PROBLEM_SAFE_DETAIL_NOT_FOUND,
            "room_not_found",
            "/api/v1/rooms/room_night_wire/snapshot",
            false,
        ),
        (
            ProblemDetails::not_found(NotFoundCode::NotFound, "/unknown"),
            StatusCode::NOT_FOUND,
            PROBLEM_SAFE_TYPE_NOT_FOUND,
            PROBLEM_SAFE_TITLE_NOT_FOUND,
            PROBLEM_SAFE_DETAIL_NOT_FOUND,
            "not_found",
            "/unknown",
            false,
        ),
        (
            ProblemDetails::submission_conflict(
                SubmissionConflictCode::ConflictingIdempotencyKey,
                "/api/v1/rooms/room_night_wire/submissions",
            ),
            StatusCode::CONFLICT,
            PROBLEM_SAFE_TYPE_SUBMISSION_CONFLICT,
            PROBLEM_SAFE_TITLE_SUBMISSION_CONFLICT,
            PROBLEM_SAFE_DETAIL_SUBMISSION_CONFLICT,
            "conflicting_idempotency_key",
            "/api/v1/rooms/room_night_wire/submissions",
            false,
        ),
        (
            ProblemDetails::submission_conflict(
                SubmissionConflictCode::StaleRevision,
                "/api/v1/rooms/room_night_wire/submissions",
            ),
            StatusCode::CONFLICT,
            PROBLEM_SAFE_TYPE_SUBMISSION_CONFLICT,
            PROBLEM_SAFE_TITLE_SUBMISSION_CONFLICT,
            PROBLEM_SAFE_DETAIL_SUBMISSION_CONFLICT,
            "stale_revision",
            "/api/v1/rooms/room_night_wire/submissions",
            false,
        ),
        (
            ProblemDetails::stale_revision_conflict("/api/v1/preferences"),
            StatusCode::CONFLICT,
            PROBLEM_SAFE_TYPE_STALE_REVISION_CONFLICT,
            PROBLEM_SAFE_TITLE_STALE_REVISION_CONFLICT,
            PROBLEM_SAFE_DETAIL_STALE_REVISION_CONFLICT,
            "stale_revision",
            "/api/v1/preferences",
            false,
        ),
        (
            ProblemDetails::internal("/api/v1/session/bootstrap"),
            StatusCode::INTERNAL_SERVER_ERROR,
            PROBLEM_SAFE_TYPE_INTERNAL,
            PROBLEM_SAFE_TITLE_INTERNAL,
            PROBLEM_SAFE_DETAIL_INTERNAL,
            "internal_error",
            "/api/v1/session/bootstrap",
            false,
        ),
        (
            ProblemDetails::unavailable("/api/v1/preferences"),
            StatusCode::SERVICE_UNAVAILABLE,
            PROBLEM_SAFE_TYPE_UNAVAILABLE,
            PROBLEM_SAFE_TITLE_UNAVAILABLE,
            PROBLEM_SAFE_DETAIL_UNAVAILABLE,
            "store_unavailable",
            "/api/v1/preferences",
            false,
        ),
    ];

    for (
        problem,
        expected_status,
        expected_type,
        expected_title,
        expected_detail,
        expected_code,
        expected_instance,
        expect_errors,
    ) in cases
    {
        let original = problem.clone();
        let (status, headers, body) = read_response_json(problem.into_response()).await;
        assert_problem_headers(&headers);
        assert_eq!(status, expected_status);

        let object = body.as_object().expect("problem body must be JSON object");
        assert_eq!(body["type"].as_str(), Some(expected_type));
        assert_eq!(body["title"].as_str(), Some(expected_title));
        assert_eq!(
            body["status"].as_u64(),
            Some(u64::from(expected_status.as_u16()))
        );
        assert_eq!(body["detail"].as_str(), Some(expected_detail));
        assert_eq!(body["code"].as_str(), Some(expected_code));
        assert_eq!(body["instance"].as_str(), Some(expected_instance));

        if expect_errors {
            assert_eq!(object.len(), 7);
            assert_eq!(body["errors"].as_array().map(Vec::len), Some(2));
        } else {
            assert_eq!(object.len(), 6);
            assert!(
                !object.contains_key("errors"),
                "non-validation problem must omit errors field: {body}"
            );
        }

        let parsed =
            ProblemDetails::parse_wire_value(&body, status).expect("wire problem must round-trip");
        assert_eq!(parsed, original);
    }
}

#[test]
fn golden_problem_example_matches_problem_details_contract() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let fixture_path = manifest_dir.join("../../contracts/examples/problem.json");
    let raw = std::fs::read_to_string(&fixture_path).expect("golden problem.json must be readable");
    let fixture: Value = serde_json::from_str(&raw).expect("golden problem.json must parse");

    let parsed = ProblemDetails::parse_wire_value(&fixture, StatusCode::BAD_REQUEST)
        .expect("golden problem.json must satisfy ProblemDetails");
    let reconstructed = ProblemDetails::try_validation(
        "/api/v1/rooms/room_night_wire/submissions",
        vec![
            ProblemFieldError::new("prompt", "required", "prompt is required")
                .expect("golden field error"),
        ],
    )
    .expect("reconstructed golden validation problem");

    assert_eq!(parsed, reconstructed);
    assert_eq!(
        serde_json::to_value(&reconstructed).expect("serialize reconstructed"),
        fixture
    );
}

#[test]
fn safe_text_invariants_reject_sensitive_terms_echoed_values_controls_and_oversized_text() {
    for title in [
        PROBLEM_SAFE_TITLE_VALIDATION,
        PROBLEM_SAFE_TITLE_UNAUTHORIZED,
        PROBLEM_SAFE_TITLE_BOOTSTRAP_UNAUTHORIZED,
        PROBLEM_SAFE_TITLE_FORBIDDEN,
        PROBLEM_SAFE_TITLE_NOT_FOUND,
        PROBLEM_SAFE_TITLE_SUBMISSION_CONFLICT,
        PROBLEM_SAFE_TITLE_STALE_REVISION_CONFLICT,
        PROBLEM_SAFE_TITLE_INTERNAL,
        PROBLEM_SAFE_TITLE_UNAVAILABLE,
    ] {
        assert!(
            is_safe_problem_text(title, MAX_PROBLEM_TITLE_CHARS),
            "safe title rejected: {title:?}"
        );
    }

    for detail in [
        PROBLEM_SAFE_DETAIL_VALIDATION,
        PROBLEM_SAFE_DETAIL_UNAUTHORIZED,
        PROBLEM_SAFE_DETAIL_BOOTSTRAP_UNAUTHORIZED,
        PROBLEM_SAFE_DETAIL_FORBIDDEN,
        PROBLEM_SAFE_DETAIL_NOT_FOUND,
        PROBLEM_SAFE_DETAIL_SUBMISSION_CONFLICT,
        PROBLEM_SAFE_DETAIL_STALE_REVISION_CONFLICT,
        PROBLEM_SAFE_DETAIL_INTERNAL,
        PROBLEM_SAFE_DETAIL_UNAVAILABLE,
        PROBLEM_SAFE_DEFAULT_FIELD_MESSAGE,
    ] {
        assert!(
            is_safe_problem_text(detail, MAX_PROBLEM_TEXT_CHARS),
            "safe detail rejected: {detail:?}"
        );
    }

    for rejected in [
        "",
        "Invalid secret provided",
        "SECRET mismatch",
        "Session token rejected",
        "Bad PaSsWoRd field",
        "Missing cookie header",
        "Bearer auth failed",
        "The submitted value is invalid",
        "SUBMITTED   VALUE rejected",
        "submitted\u{00A0}value failed",
        "Field value was 42",
        "VALUE   WAS rejected",
        "Line one\nLine two",
        "Line one\rLine two",
        "Control\0byte",
        "Tab\tcharacter",
        "Line sep\u{2028}break",
        "Paragraph\u{2029}break",
    ] {
        assert!(
            !is_safe_problem_text(rejected, MAX_PROBLEM_TEXT_CHARS),
            "unsafe text must be rejected: {rejected:?}"
        );
    }

    let max_multibyte = "é".repeat(MAX_PROBLEM_TEXT_CHARS);
    assert!(is_safe_problem_text(&max_multibyte, MAX_PROBLEM_TEXT_CHARS));
    let over_multibyte = "é".repeat(MAX_PROBLEM_TEXT_CHARS + 1);
    assert!(!is_safe_problem_text(
        &over_multibyte,
        MAX_PROBLEM_TEXT_CHARS
    ));

    let max_title = "a".repeat(MAX_PROBLEM_TITLE_CHARS);
    assert!(is_safe_problem_text(&max_title, MAX_PROBLEM_TITLE_CHARS));
    let over_title = "a".repeat(MAX_PROBLEM_TITLE_CHARS + 1);
    assert!(!is_safe_problem_text(&over_title, MAX_PROBLEM_TITLE_CHARS));
}

#[test]
fn field_error_and_instance_validators_enforce_exact_openapi_patterns_and_sanitize() {
    for valid_field in [
        "prompt",
        "$body",
        "$query",
        "_meta",
        "items[0].room-id",
        "secret",
    ] {
        assert!(
            is_valid_field_name(valid_field),
            "valid field rejected: {valid_field:?}"
        );
    }
    for invalid_field in [
        "",
        "1prompt",
        "a$b",
        "prompt value",
        "prompt/path",
        &"a".repeat(121),
    ] {
        assert!(
            !is_valid_field_name(invalid_field),
            "invalid field accepted: {invalid_field:?}"
        );
        assert_eq!(
            ProblemFieldError::new(invalid_field, "required", "field is required"),
            Err(ProblemContractError::InvalidFieldName)
        );
    }

    for valid_code in ["required", "too_long", "a", "invalid.format_2"] {
        assert!(
            is_valid_problem_code(valid_code),
            "valid code rejected: {valid_code:?}"
        );
    }
    for invalid_code in ["", "Required", "bad-code", "1code", "_code", "a b"] {
        assert!(
            !is_valid_problem_code(invalid_code),
            "invalid code accepted: {invalid_code:?}"
        );
        assert_eq!(
            ProblemFieldError::new("prompt", invalid_code, "prompt is required"),
            Err(ProblemContractError::InvalidFieldCode)
        );
    }

    assert_eq!(
        ProblemFieldError::new("prompt", "invalid", "submitted value was bad-secret"),
        Err(ProblemContractError::UnsafeText)
    );

    let sanitized =
        ProblemFieldError::sanitized("bad field!", "BAD-CODE", "value was top-secret-123");
    assert_eq!(sanitized.field(), PROBLEM_SAFE_DEFAULT_FIELD);
    assert_eq!(sanitized.code(), PROBLEM_SAFE_DEFAULT_FIELD_CODE);
    assert_eq!(sanitized.message(), PROBLEM_SAFE_DEFAULT_FIELD_MESSAGE);
    assert!(!sanitized.message().contains("top-secret-123"));

    for valid_instance in [
        "/",
        "/unknown",
        "/api/v1/preferences",
        "/api/v1/rooms/room_night_wire/submissions",
    ] {
        assert!(is_valid_problem_instance(valid_instance));
        assert_eq!(sanitize_problem_instance(valid_instance), valid_instance);
    }
    for invalid_instance in [
        "",
        "api/v1/rooms",
        "/api/v1/rooms/../secret",
        "/api/v1/rooms?token=abc",
        "/api/v1/rooms/bad space",
        &format!("/{}", "a".repeat(240)),
    ] {
        assert!(
            !is_valid_problem_instance(invalid_instance),
            "invalid instance accepted: {invalid_instance:?}"
        );
        assert_eq!(
            sanitize_problem_instance(invalid_instance),
            PROBLEM_FALLBACK_INSTANCE
        );
    }

    assert_eq!(safe_known_instance("/api/v1/rooms"), "/api/v1/rooms");
    assert_eq!(
        safe_known_instance("/api/v1/rooms/untrusted-secret-path"),
        PROBLEM_FALLBACK_INSTANCE
    );

    assert_eq!(
        ProblemDetails::try_validation("/api/v1/preferences", vec![]),
        Err(ProblemContractError::EmptyValidationErrors)
    );
    assert_eq!(
        ProblemDetails::try_validation(
            "relative/path",
            vec![ProblemFieldError::new("prompt", "required", "prompt is required").unwrap()],
        ),
        Err(ProblemContractError::InvalidInstance)
    );
    let fallback_validation = ProblemDetails::validation("/bad?secret=1", vec![]);
    assert_eq!(fallback_validation.instance(), PROBLEM_FALLBACK_INSTANCE);
    assert_eq!(fallback_validation.errors().map(<[_]>::len), Some(1));
}

#[test]
fn wire_parser_rejects_mismatched_status_extra_keys_invalid_codes_and_leaking_messages() {
    let status_mismatch = json!({
        "type": PROBLEM_SAFE_TYPE_UNAUTHORIZED,
        "title": PROBLEM_SAFE_TITLE_UNAUTHORIZED,
        "status": 401,
        "detail": PROBLEM_SAFE_DETAIL_UNAUTHORIZED,
        "code": "unauthorized",
        "instance": "/api/v1/session"
    });
    assert_eq!(
        ProblemDetails::parse_wire_value(&status_mismatch, StatusCode::FORBIDDEN),
        Err(ProblemContractError::StatusMismatch)
    );

    let non_validation_with_errors = json!({
        "type": PROBLEM_SAFE_TYPE_UNAUTHORIZED,
        "title": PROBLEM_SAFE_TITLE_UNAUTHORIZED,
        "status": 401,
        "detail": PROBLEM_SAFE_DETAIL_UNAUTHORIZED,
        "code": "unauthorized",
        "instance": "/api/v1/session",
        "errors": []
    });
    assert_eq!(
        ProblemDetails::parse_wire_value(&non_validation_with_errors, StatusCode::UNAUTHORIZED),
        Err(ProblemContractError::UnexpectedErrorsField)
    );

    let extra_property = json!({
        "type": PROBLEM_SAFE_TYPE_INTERNAL,
        "title": PROBLEM_SAFE_TITLE_INTERNAL,
        "status": 500,
        "detail": PROBLEM_SAFE_DETAIL_INTERNAL,
        "code": "internal_error",
        "instance": "/api/v1/session",
        "stack_trace": "panic at src/main.rs"
    });
    assert_eq!(
        ProblemDetails::parse_wire_value(&extra_property, StatusCode::INTERNAL_SERVER_ERROR),
        Err(ProblemContractError::UnexpectedExtraField)
    );

    let cross_variant_code = json!({
        "type": PROBLEM_SAFE_TYPE_UNAUTHORIZED,
        "title": PROBLEM_SAFE_TITLE_UNAUTHORIZED,
        "status": 401,
        "detail": PROBLEM_SAFE_DETAIL_UNAUTHORIZED,
        "code": "invalid_bootstrap_secret",
        "instance": "/api/v1/session"
    });
    assert_eq!(
        ProblemDetails::parse_wire_value(&cross_variant_code, StatusCode::UNAUTHORIZED),
        Err(ProblemContractError::InvalidVariantTuple)
    );

    let empty_validation_errors = json!({
        "type": PROBLEM_SAFE_TYPE_VALIDATION,
        "title": PROBLEM_SAFE_TITLE_VALIDATION,
        "status": 400,
        "detail": PROBLEM_SAFE_DETAIL_VALIDATION,
        "code": "validation_error",
        "instance": "/api/v1/preferences",
        "errors": []
    });
    assert_eq!(
        ProblemDetails::parse_wire_value(&empty_validation_errors, StatusCode::BAD_REQUEST),
        Err(ProblemContractError::EmptyValidationErrors)
    );

    let echoing_validation_message = json!({
        "type": PROBLEM_SAFE_TYPE_VALIDATION,
        "title": PROBLEM_SAFE_TITLE_VALIDATION,
        "status": 400,
        "detail": PROBLEM_SAFE_DETAIL_VALIDATION,
        "code": "validation_error",
        "instance": "/api/v1/preferences",
        "errors": [
            {
                "field": "prompt",
                "code": "invalid",
                "message": "submitted value leaked-input"
            }
        ]
    });
    assert_eq!(
        ProblemDetails::parse_wire_value(&echoing_validation_message, StatusCode::BAD_REQUEST),
        Err(ProblemContractError::UnsafeText)
    );

    let missing_field_error_message = json!({
        "type": PROBLEM_SAFE_TYPE_VALIDATION,
        "title": PROBLEM_SAFE_TITLE_VALIDATION,
        "status": 400,
        "detail": PROBLEM_SAFE_DETAIL_VALIDATION,
        "code": "validation_error",
        "instance": "/api/v1/preferences",
        "errors": [
            {
                "field": "prompt",
                "code": "required"
            }
        ]
    });
    assert_eq!(
        ProblemDetails::parse_wire_value(&missing_field_error_message, StatusCode::BAD_REQUEST),
        Err(ProblemContractError::MissingRequiredField)
    );

    let missing_validation_errors_field = json!({
        "type": PROBLEM_SAFE_TYPE_VALIDATION,
        "title": PROBLEM_SAFE_TITLE_VALIDATION,
        "status": 400,
        "detail": PROBLEM_SAFE_DETAIL_VALIDATION,
        "code": "validation_error",
        "instance": "/api/v1/preferences"
    });
    assert_eq!(
        ProblemDetails::parse_wire_value(&missing_validation_errors_field, StatusCode::BAD_REQUEST),
        Err(ProblemContractError::MissingRequiredField)
    );

    let float_status_field = json!({
        "type": PROBLEM_SAFE_TYPE_UNAUTHORIZED,
        "title": PROBLEM_SAFE_TITLE_UNAUTHORIZED,
        "status": 401.0,
        "detail": PROBLEM_SAFE_DETAIL_UNAUTHORIZED,
        "code": "unauthorized",
        "instance": "/api/v1/session"
    });
    assert_eq!(
        ProblemDetails::parse_wire_value(&float_status_field, StatusCode::UNAUTHORIZED),
        Err(ProblemContractError::InvalidFieldType)
    );

    let non_string_code_field = json!({
        "type": PROBLEM_SAFE_TYPE_UNAUTHORIZED,
        "title": PROBLEM_SAFE_TITLE_UNAUTHORIZED,
        "status": 401,
        "detail": PROBLEM_SAFE_DETAIL_UNAUTHORIZED,
        "code": 401,
        "instance": "/api/v1/session"
    });
    assert_eq!(
        ProblemDetails::parse_wire_value(&non_string_code_field, StatusCode::UNAUTHORIZED),
        Err(ProblemContractError::InvalidFieldType)
    );
}

struct TempDirGuard(std::path::PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn live_routes_emit_rfc9457_problems_without_echoing_sensitive_inputs() {
    let temp_dir = TempDirGuard(std::env::temp_dir().join(format!(
        "tq-problem-details-tdd-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    )));
    std::fs::create_dir_all(&temp_dir.0).expect("temp dir");
    let db_path = temp_dir.0.join("terminalq.sqlite");
    let preferences = PreferenceStore::open(&db_path)
        .await
        .expect("open preference store");
    sqlx::query(
        "INSERT INTO principals (id, kind, display_name, created_at) VALUES ('prn_owner_human', 'human', 'Local Owner', '2026-01-01T00:00:00Z')",
    )
    .execute(preferences.pool())
    .await
    .expect("seed owner principal");

    let bootstrap_secret = "valid-bootstrap-fixture-secret-0123456789";
    let auth = AuthState::from_bootstrap_secret(bootstrap_secret, Mode::Synthetic);
    let app = routes::router_with_preferences(auth.clone(), preferences)
        .layer(middleware::from_fn(routes::enforce_local_request));

    // 1. Forbidden host guard never echoes untrusted host or secret path.
    let bad_host_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/v1/leaked-path-sentinel-999")
                .header(HOST, "evil.example.invalid:7313")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let (status, headers, body) = read_response_json(bad_host_resp).await;
    assert_problem_headers(&headers);
    assert_eq!(status, StatusCode::FORBIDDEN);
    let parsed = ProblemDetails::parse_wire_value(&body, status).expect("valid forbidden problem");
    assert_eq!(parsed.code(), "forbidden_host");
    assert_eq!(parsed.instance(), PROBLEM_FALLBACK_INSTANCE);
    let serialized = body.to_string();
    assert!(!serialized.contains("evil.example.invalid"));
    assert!(!serialized.contains("leaked-path-sentinel-999"));

    // 2. Wrong bootstrap secret returns 401 BootstrapUnauthorizedProblem without echoing secret.
    let wrong_secret = "wrong-bootstrap-sentinel-xyz789";
    let wrong_boot_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/session/bootstrap")
                .header(HOST, "127.0.0.1:7313")
                .header(ORIGIN, "http://127.0.0.1:7313")
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "secret": wrong_secret }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let (status, headers, body) = read_response_json(wrong_boot_resp).await;
    assert_problem_headers(&headers);
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let parsed =
        ProblemDetails::parse_wire_value(&body, status).expect("valid bootstrap unauthorized");
    assert_eq!(parsed.code(), "invalid_bootstrap_secret");
    assert!(!body.to_string().contains(wrong_secret));

    // 3. Exchange real bootstrap secret to get an authenticated session cookie.
    let ok_boot_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/session/bootstrap")
                .header(HOST, "127.0.0.1:7313")
                .header(ORIGIN, "http://127.0.0.1:7313")
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "secret": bootstrap_secret }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok_boot_resp.status(), StatusCode::OK);
    let cookie_pair = ok_boot_resp
        .headers()
        .get("set-cookie")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .expect("session cookie")
        .to_owned();

    // 4. Validation failure on PUT /api/v1/preferences never echoes submitted invalid room ID.
    let sensitive_invalid_room = "NOT_A_ROOM_top-secret-sentinel-555";
    let bad_pref_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/v1/preferences")
                .header(HOST, "127.0.0.1:7313")
                .header(ORIGIN, "http://127.0.0.1:7313")
                .header(COOKIE, &cookie_pair)
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "last_selected_room_id": sensitive_invalid_room }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let (status, headers, body) = read_response_json(bad_pref_resp).await;
    assert_problem_headers(&headers);
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let parsed = ProblemDetails::parse_wire_value(&body, status).expect("valid validation problem");
    assert_eq!(parsed.code(), "validation_error");
    assert_eq!(
        parsed.errors().expect("field errors")[0].field(),
        "last_selected_room_id"
    );
    assert!(!body.to_string().contains(sensitive_invalid_room));

    // 5. Stale revision on PUT /api/v1/preferences returns 409 StaleRevisionConflictProblem.
    let stale_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/v1/preferences")
                .header(HOST, "127.0.0.1:7313")
                .header(ORIGIN, "http://127.0.0.1:7313")
                .header(COOKIE, &cookie_pair)
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "last_selected_room_id": null, "expected_revision": 999 }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let (status, headers, body) = read_response_json(stale_resp).await;
    assert_problem_headers(&headers);
    assert_eq!(status, StatusCode::CONFLICT);
    let parsed =
        ProblemDetails::parse_wire_value(&body, status).expect("valid stale revision conflict");
    assert_eq!(parsed.code(), "stale_revision");
    assert_eq!(parsed.detail(), PROBLEM_SAFE_DETAIL_STALE_REVISION_CONFLICT);

    // 6. Missing room on GET /api/v1/rooms/{room_id}/snapshot returns 404 NotFoundProblem.
    let missing_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/v1/rooms/room_missing_999/snapshot")
                .header(HOST, "127.0.0.1:7313")
                .header(COOKIE, &cookie_pair)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let (status, headers, body) = read_response_json(missing_resp).await;
    assert_problem_headers(&headers);
    assert_eq!(status, StatusCode::NOT_FOUND);
    let parsed = ProblemDetails::parse_wire_value(&body, status).expect("valid not found problem");
    assert_eq!(parsed.code(), "room_not_found");

    // 7. Unauthenticated GET /api/v1/session returns 401 UnauthorizedProblem.
    let unauth_resp = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/v1/session")
                .header(HOST, "127.0.0.1:7313")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let (status, headers, body) = read_response_json(unauth_resp).await;
    assert_problem_headers(&headers);
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let parsed =
        ProblemDetails::parse_wire_value(&body, status).expect("valid unauthorized problem");
    assert_eq!(parsed.code(), "unauthorized");

    // 8. Missing preference store returns 503 UnavailableProblem.
    let no_store_app =
        routes::router(auth).layer(middleware::from_fn(routes::enforce_local_request));
    let unavail_resp = no_store_app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/v1/preferences")
                .header(HOST, "127.0.0.1:7313")
                .header(COOKIE, &cookie_pair)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let (status, headers, body) = read_response_json(unavail_resp).await;
    assert_problem_headers(&headers);
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let parsed =
        ProblemDetails::parse_wire_value(&body, status).expect("valid unavailable problem");
    assert_eq!(parsed.code(), "store_unavailable");
}
