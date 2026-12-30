//! Authenticated transport for `PATCH /api/v1/rooms/{room_id}/mandate`.
//!
//! Enforces cookie authentication, safe RFC 9457 error responses (never HTTP
//! `422`), strict non-null field deserialization, non-echoing validation
//! diagnostics, optimistic concurrency (`expected_revision`), and
//! principal-scoped idempotency conflicts (`409 MandateConflictProblem`).

use crate::auth::AuthState;
use crate::errors::{
    CACHE_CONTROL_NO_STORE, NotFoundCode, PROBLEM_MEDIA_TYPE, ProblemDetails, ProblemFieldError,
    sanitize_problem_instance,
};
use crate::routes;
use crate::submission::{
    ExpectedRevision, INVALID_REVISION_MARKER, deserialize_non_null_revision, safe_room_instance,
    valid_idempotency_key,
};
use axum::body::Bytes;
use axum::extract::Path;
use axum::extract::rejection::{BytesRejection, PathRejection};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Deserializer};
use terminalq_runtime::night_wire_mandate::{
    MandateConflictCode, MandateError, MandateUpdateCommand,
};
use terminalq_runtime::submission::{NightWireSubmissionService, SubmissionError};
use terminalq_store::startup::SEED_ROOM_ID;
use terminalq_store::tx::MutationError;

pub use terminalq_runtime::night_wire_mandate::{
    MandateArtifact, MandateConflictProblem, MandateUpdateResult, MandateUpdateWithComparison,
    RebriefStatus,
};

const FALLBACK_MANDATE_INSTANCE: &str = "/api/v1/rooms/_/mandate";
const MAX_MANDATE_ROOM_ID_LEN: usize = 240 - "/api/v1/rooms//mandate".len();

const INVALID_RISK_BAND_TYPE_MARKER: &str = "risk_band must be a string when present";
const INVALID_HORIZON_TYPE_MARKER: &str = "horizon must be a string when present";
const INVALID_COVERAGE_TYPE_MARKER: &str = "coverage must be a string when present";
const INVALID_IDEMPOTENCY_KEY_TYPE_MARKER: &str = "idempotency_key must be a string when present";

const VALID_RISK_BANDS: [&str; 3] = ["conservative", "balanced", "active"];
const VALID_HORIZONS: [&str; 3] = ["5y", "10y", "20y"];
const VALID_COVERAGES: [&str; 3] = ["us", "usdm", "global"];

/// Wire request body for `PATCH /api/v1/rooms/{room_id}/mandate` matching
/// `components.schemas.MandateUpdateRequest` in `contracts/openapi.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MandateUpdateRequest {
    #[serde(default, deserialize_with = "deserialize_non_null_risk_band")]
    pub risk_band: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_horizon")]
    pub horizon: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_coverage")]
    pub coverage: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_revision")]
    pub expected_revision: Option<ExpectedRevision>,
    #[serde(default, deserialize_with = "deserialize_non_null_idempotency_key")]
    pub idempotency_key: Option<String>,
}

fn deserialize_non_null_string_with_marker<'de, D>(
    deserializer: D,
    marker: &'static str,
) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    String::deserialize(deserializer)
        .map(Some)
        .map_err(|_| serde::de::Error::custom(marker))
}

fn deserialize_non_null_risk_band<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    deserialize_non_null_string_with_marker(deserializer, INVALID_RISK_BAND_TYPE_MARKER)
}

fn deserialize_non_null_horizon<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    deserialize_non_null_string_with_marker(deserializer, INVALID_HORIZON_TYPE_MARKER)
}

fn deserialize_non_null_coverage<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    deserialize_non_null_string_with_marker(deserializer, INVALID_COVERAGE_TYPE_MARKER)
}

fn deserialize_non_null_idempotency_key<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    deserialize_non_null_string_with_marker(deserializer, INVALID_IDEMPOTENCY_KEY_TYPE_MARKER)
}

impl MandateUpdateRequest {
    /// Validates semantic constraints against the Night Wire server vocabulary
    /// and contract identifier bounds without echoing caller input.
    pub fn validate(&self) -> Result<(), Vec<ProblemFieldError>> {
        let mut errors = Vec::new();

        if self.risk_band.is_none() && self.horizon.is_none() && self.coverage.is_none() {
            errors.push(ProblemFieldError::sanitized(
                "mandate",
                "at_least_one_field_required",
                "At least one of risk_band, horizon, or coverage must be provided.",
            ));
        }

        if let Some(raw) = self.risk_band.as_deref() {
            if !VALID_RISK_BANDS.contains(&raw) {
                errors.push(ProblemFieldError::sanitized(
                    "risk_band",
                    "invalid_enum",
                    "Risk band must be one of conservative, balanced, or active.",
                ));
            }
        }

        if let Some(raw) = self.horizon.as_deref() {
            if !VALID_HORIZONS.contains(&raw) {
                errors.push(ProblemFieldError::sanitized(
                    "horizon",
                    "invalid_enum",
                    "Horizon must be one of 5y, 10y, or 20y.",
                ));
            }
        }

        if let Some(raw) = self.coverage.as_deref() {
            if !VALID_COVERAGES.contains(&raw) {
                errors.push(ProblemFieldError::sanitized(
                    "coverage",
                    "invalid_enum",
                    "Coverage must be one of us, usdm, or global.",
                ));
            }
        }

        if let Some(raw) = self.idempotency_key.as_deref() {
            if !valid_idempotency_key(raw) {
                errors.push(ProblemFieldError::sanitized(
                    "idempotency_key",
                    "invalid_format",
                    "Idempotency key must contain 8 to 128 contract-safe characters.",
                ));
            }
        }

        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }
}

pub(crate) async fn handle_update_mandate(
    auth: &AuthState,
    service: Option<&NightWireSubmissionService>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let Some(session) = routes::authenticated_session(auth, &headers) else {
        return routes::unauthorized(FALLBACK_MANDATE_INSTANCE);
    };
    let room_id = match path {
        Ok(Path(room_id)) => room_id,
        Err(_) => {
            return routes::validation(
                FALLBACK_MANDATE_INSTANCE,
                "room_id",
                "invalid_format",
                "Room identifier is invalid.",
            );
        }
    };
    let instance = safe_room_instance(&room_id, "mandate");
    let instance = instance.as_str();
    if routes::parse_contract_room_id(&room_id).is_err() || room_id.len() > MAX_MANDATE_ROOM_ID_LEN
    {
        return routes::validation(
            instance,
            "room_id",
            "invalid_identifier",
            "Room identifier is invalid.",
        );
    }
    if uri.query().is_some() {
        return routes::validation(
            instance,
            "$query",
            "not_allowed",
            "Query parameters are not allowed for this operation.",
        );
    }
    if !routes::is_application_json(&headers) {
        return routes::validation(
            instance,
            "$body",
            "invalid_json",
            "A valid JSON request body is required.",
        );
    }
    let bytes = match routes::extract_strict_json_bytes(
        instance,
        body,
        routes::DEFAULT_JSON_BODY_LIMIT_BYTES,
    ) {
        Ok(bytes) => bytes,
        Err(response) => return response,
    };
    let request = match serde_json::from_slice::<MandateUpdateRequest>(&bytes) {
        Ok(request) => request,
        Err(error) => return serde_error_problem(instance, &error),
    };
    if let Err(errors) = request.validate() {
        return ProblemDetails::validation(instance, errors).into_response();
    }

    let Some(service) = service else {
        return ProblemDetails::unavailable(instance).into_response();
    };

    if room_id != SEED_ROOM_ID {
        return match service
            .authorize_room_member(&room_id, session.principal.principal_id.as_str())
            .await
        {
            Ok(()) | Err(SubmissionError::RoomNotFound | SubmissionError::RoomMismatch) => {
                ProblemDetails::not_found(NotFoundCode::RoomNotFound, instance).into_response()
            }
            Err(SubmissionError::ActorNotRoomMember) => routes::forbidden("forbidden", instance),
            Err(
                SubmissionError::SyntheticModeRequired
                | SubmissionError::Persistence(MutationError::Storage(_)),
            ) => ProblemDetails::unavailable(instance).into_response(),
            Err(_) => routes::internal_problem(instance),
        };
    }

    let command = MandateUpdateCommand {
        room_id,
        actor_principal_id: session.principal.principal_id.to_string(),
        risk_band: request.risk_band,
        horizon: request.horizon,
        coverage: request.coverage,
        expected_revision: request
            .expected_revision
            .map(ExpectedRevision::unmatchable_guard),
        idempotency_key: request.idempotency_key,
    };

    match service.update_mandate_with_comparison(command).await {
        Ok(result) => routes::json_response(StatusCode::OK, result),
        Err(error) => mandate_error_response(instance, error),
    }
}

fn serde_error_problem(instance: &str, error: &serde_json::Error) -> Response {
    let text = error.to_string();
    if text.contains("unknown field") {
        return routes::validation(
            instance,
            "$body",
            "invalid_json",
            "A valid JSON request body is required.",
        );
    }
    if text.contains(INVALID_REVISION_MARKER) {
        return routes::validation(
            instance,
            "expected_revision",
            "invalid_type",
            "Expected revision must be a non-negative integer when present.",
        );
    }
    if text.contains(INVALID_RISK_BAND_TYPE_MARKER) {
        return routes::validation(
            instance,
            "risk_band",
            "invalid_type",
            "Risk band must be a string when present.",
        );
    }
    if text.contains(INVALID_HORIZON_TYPE_MARKER) {
        return routes::validation(
            instance,
            "horizon",
            "invalid_type",
            "Horizon must be a string when present.",
        );
    }
    if text.contains(INVALID_COVERAGE_TYPE_MARKER) {
        return routes::validation(
            instance,
            "coverage",
            "invalid_type",
            "Coverage must be a string when present.",
        );
    }
    if text.contains(INVALID_IDEMPOTENCY_KEY_TYPE_MARKER) {
        return routes::validation(
            instance,
            "idempotency_key",
            "invalid_type",
            "Idempotency key must be a string when present.",
        );
    }
    routes::validation(
        instance,
        "$body",
        "invalid_json",
        "A valid JSON request body is required.",
    )
}

fn mandate_error_response(instance: &str, error: MandateError) -> Response {
    match error {
        MandateError::Validation(errors) => {
            let field_errors = errors
                .into_iter()
                .map(|err| ProblemFieldError::sanitized(&err.field, &err.code, &err.message))
                .collect();
            ProblemDetails::validation(instance, field_errors).into_response()
        }
        MandateError::Conflict { code, .. } => mandate_conflict_response(code, instance),
        MandateError::ActorNotRoomMember => routes::forbidden("forbidden", instance),
        MandateError::RoomNotFound => {
            ProblemDetails::not_found(NotFoundCode::RoomNotFound, instance).into_response()
        }
        MandateError::Persistence(MutationError::Storage(_)) => {
            ProblemDetails::unavailable(instance).into_response()
        }
        MandateError::CorruptState(_) | MandateError::Persistence(_) => {
            routes::internal_problem(instance)
        }
    }
}

/// Serializes an exact RFC 9457 `409 MandateConflictProblem` response matching
/// `components.schemas.MandateConflictProblem` in `contracts/openapi.yaml`.
pub fn mandate_conflict_response(code: MandateConflictCode, instance: &str) -> Response {
    let safe_instance = sanitize_problem_instance(instance);
    let problem = MandateConflictProblem::new(code, safe_instance);
    let Ok(body) = serde_json::to_vec(&problem) else {
        return routes::internal_problem(instance);
    };
    let mut response = (StatusCode::CONFLICT, body).into_response();
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static(PROBLEM_MEDIA_TYPE));
    response.headers_mut().insert(
        CACHE_CONTROL,
        HeaderValue::from_static(CACHE_CONTROL_NO_STORE),
    );
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_mandate_requests_parse_and_validate() {
        let req: MandateUpdateRequest = serde_json::from_value(serde_json::json!({
            "risk_band": "conservative",
            "horizon": "10y",
            "coverage": "usdm",
            "expected_revision": 4,
            "idempotency_key": "mandate-key:0001"
        }))
        .expect("valid request");
        assert_eq!(req.validate(), Ok(()));
    }

    #[test]
    fn empty_or_invalid_vocabulary_mandate_request_fails_validation() {
        let empty: MandateUpdateRequest =
            serde_json::from_value(serde_json::json!({})).expect("empty object parses");
        let errors = empty.validate().expect_err("empty must fail");
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].field(), "mandate");
        assert_eq!(errors[0].code(), "at_least_one_field_required");

        let bad: MandateUpdateRequest = serde_json::from_value(serde_json::json!({
            "risk_band": "aggressive_secret_token",
            "horizon": "99y",
            "coverage": "mars",
            "idempotency_key": "short"
        }))
        .expect("wrong vocabulary parses");
        let errors = bad.validate().expect_err("invalid vocabulary must fail");
        assert_eq!(errors.len(), 4);
        assert_eq!(errors[0].field(), "risk_band");
        assert_eq!(errors[1].field(), "horizon");
        assert_eq!(errors[2].field(), "coverage");
        assert_eq!(errors[3].field(), "idempotency_key");
        for err in &errors {
            assert!(!err.message().contains("aggressive_secret_token"));
            assert!(!err.message().contains("99y"));
            assert!(!err.message().contains("mars"));
        }
    }

    #[test]
    fn explicit_null_and_unknown_properties_are_rejected_at_deserialization() {
        for raw in [
            r#"{"risk_band":null}"#,
            r#"{"horizon":null}"#,
            r#"{"coverage":null}"#,
            r#"{"risk_band":"balanced","expected_revision":null}"#,
            r#"{"risk_band":"balanced","idempotency_key":null}"#,
            r#"{"risk_band":"balanced","extra_field":true}"#,
        ] {
            assert!(
                serde_json::from_str::<MandateUpdateRequest>(raw).is_err(),
                "expected deserialization error for {raw}"
            );
        }
    }
}
