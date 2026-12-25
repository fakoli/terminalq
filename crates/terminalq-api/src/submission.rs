//! Authenticated transport for the scripted Night Wire submission operation.

use crate::auth::AuthState;
use crate::routes;
use axum::extract::rejection::{JsonRejection, PathRejection};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Deserializer};
use serde_json::value::RawValue;
use terminalq_runtime::submission::{SubmissionCommand, SubmissionError};
use terminalq_store::tx::MutationError;

pub use terminalq_runtime::night_wire::{SubmissionResult, SubmissionStatus};
pub use terminalq_runtime::submission::{
    NIGHT_WIRE_STARTER_PROMPT, NightWireSubmissionService, SyntheticSubmissionStore,
    UNSUPPORTED_SCOPE_EXPLANATION,
};

const INVALID_REVISION_MARKER: &str =
    "expected_revision must be a non-negative integer when present";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExpectedRevision {
    FitsU64(u64),
    AboveU64,
}

impl ExpectedRevision {
    const fn unmatchable_guard(self) -> u64 {
        match self {
            Self::FitsU64(value) => value,
            Self::AboveU64 => u64::MAX,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubmissionRequest {
    pub prompt: String,
    pub idempotency_key: String,
    #[serde(default, deserialize_with = "deserialize_non_null_revision")]
    pub expected_revision: Option<ExpectedRevision>,
}

fn deserialize_non_null_revision<'de, D>(
    deserializer: D,
) -> Result<Option<ExpectedRevision>, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = Box::<RawValue>::deserialize(deserializer)?;
    let literal = raw.get();
    if literal.is_empty() || !literal.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(serde::de::Error::custom(INVALID_REVISION_MARKER));
    }

    Ok(Some(match literal.parse::<u64>() {
        Ok(value) => ExpectedRevision::FitsU64(value),
        Err(_) => ExpectedRevision::AboveU64,
    }))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmissionRequestError {
    PromptLength,
    IdempotencyKey,
}

impl std::fmt::Display for SubmissionRequestError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PromptLength => formatter.write_str("prompt must contain 1 to 4000 characters"),
            Self::IdempotencyKey => formatter
                .write_str("idempotency_key must contain 8 to 128 contract-safe characters"),
        }
    }
}

impl std::error::Error for SubmissionRequestError {}

impl SubmissionRequest {
    pub fn validate(&self) -> Result<(), SubmissionRequestError> {
        let prompt_length = self.prompt.chars().count();
        if prompt_length == 0 || prompt_length > 4000 {
            return Err(SubmissionRequestError::PromptLength);
        }
        if !valid_idempotency_key(&self.idempotency_key) {
            return Err(SubmissionRequestError::IdempotencyKey);
        }
        Ok(())
    }
}

fn valid_idempotency_key(value: &str) -> bool {
    (8..=128).contains(&value.len())
        && value.bytes().enumerate().all(|(index, byte)| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' => true,
            b'_' | b'.' | b':' | b'-' => index > 0,
            _ => false,
        })
}

fn safe_room_instance(room_id: &str, operation: &str) -> String {
    let fallback = format!("/api/v1/rooms/_/{operation}");
    if routes::parse_contract_room_id(room_id).is_err() {
        return fallback;
    }
    let candidate = format!("/api/v1/rooms/{room_id}/{operation}");
    if candidate.len() <= 240 {
        candidate
    } else {
        fallback
    }
}

fn safe_submission_instance(room_id: &str) -> String {
    safe_room_instance(room_id, "submissions")
}

#[derive(Clone)]
struct SubmissionRouteState {
    auth: AuthState,
    service: Option<NightWireSubmissionService>,
}

pub(crate) fn router(auth: AuthState, service: Option<NightWireSubmissionService>) -> Router {
    let includes_snapshot = service.is_some();
    let router = Router::new().route("/api/v1/rooms/{room_id}/submissions", post(submit));
    let router = if includes_snapshot {
        router.route("/api/v1/rooms/{room_id}/snapshot", get(snapshot))
    } else {
        router
    };
    router.with_state(SubmissionRouteState { auth, service })
}

async fn snapshot(
    State(state): State<SubmissionRouteState>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    const FALLBACK_INSTANCE: &str = "/api/v1/rooms/_/snapshot";
    let Some(session) = routes::authenticated_session(&state.auth, &headers) else {
        return routes::unauthorized(FALLBACK_INSTANCE);
    };
    let room_id = match path {
        Ok(Path(room_id)) => room_id,
        Err(_) => return invalid_room_problem(FALLBACK_INSTANCE, "invalid_format"),
    };
    let instance = safe_room_instance(&room_id, "snapshot");
    let instance = instance.as_str();
    if routes::parse_contract_room_id(&room_id).is_err() {
        return invalid_room_problem(instance, "invalid_identifier");
    }
    if uri.query().is_some() {
        return routes::validation(
            instance,
            "$query",
            "not_allowed",
            "Query parameters are not allowed for this operation.",
        );
    }
    let Some(service) = state.service.as_ref() else {
        return submission_problem(instance, SubmissionError::SyntheticModeRequired);
    };
    match service
        .room_snapshot(&room_id, session.principal.principal_id)
        .await
    {
        Ok(snapshot) => routes::json_response(StatusCode::OK, snapshot),
        Err(error) => submission_problem(instance, error),
    }
}

async fn submit(
    State(state): State<SubmissionRouteState>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
    payload: Result<Json<SubmissionRequest>, JsonRejection>,
) -> Response {
    const FALLBACK_INSTANCE: &str = "/api/v1/rooms/_/submissions";
    let Some(session) = routes::authenticated_session(&state.auth, &headers) else {
        return routes::unauthorized(FALLBACK_INSTANCE);
    };
    let room_id = match path {
        Ok(Path(room_id)) => room_id,
        Err(_) => return invalid_room_problem(FALLBACK_INSTANCE, "invalid_format"),
    };
    let instance = safe_submission_instance(&room_id);
    let instance = instance.as_str();
    if routes::parse_contract_room_id(&room_id).is_err() {
        return invalid_room_problem(instance, "invalid_identifier");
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
    let request = match payload {
        Ok(Json(request)) => request,
        Err(rejection) if rejection.body_text().contains(INVALID_REVISION_MARKER) => {
            return routes::validation(
                instance,
                "expected_revision",
                "invalid_type",
                "Expected revision must be a non-negative integer when present.",
            );
        }
        Err(_) => {
            return routes::validation(
                instance,
                "$body",
                "invalid_json",
                "A valid JSON request body is required.",
            );
        }
    };
    if let Err(error) = request.validate() {
        return request_validation_problem(instance, error);
    }

    let Some(service) = state.service.as_ref() else {
        return submission_problem(instance, SubmissionError::SyntheticModeRequired);
    };
    let command = SubmissionCommand {
        room_id,
        actor_principal_id: session.principal.principal_id.to_string(),
        prompt: request.prompt,
        idempotency_key: request.idempotency_key,
        expected_revision: request
            .expected_revision
            .map(ExpectedRevision::unmatchable_guard),
    };
    match service.submit(command).await {
        Ok(result) => routes::json_response(StatusCode::OK, result),
        Err(error) => submission_problem(instance, error),
    }
}

fn invalid_room_problem(instance: &str, code: &'static str) -> Response {
    routes::validation(instance, "room_id", code, "Room identifier is invalid.")
}

fn request_validation_problem(instance: &str, error: SubmissionRequestError) -> Response {
    match error {
        SubmissionRequestError::PromptLength => routes::validation(
            instance,
            "prompt",
            "invalid_length",
            "Required value is missing or outside accepted bounds.",
        ),
        SubmissionRequestError::IdempotencyKey => routes::validation(
            instance,
            "idempotency_key",
            "invalid_format",
            "Required value is missing or outside accepted bounds.",
        ),
    }
}

fn submission_problem(instance: &str, error: SubmissionError) -> Response {
    match error {
        SubmissionError::ActorNotRoomMember => routes::forbidden("forbidden", instance),
        SubmissionError::RoomNotFound | SubmissionError::RoomMismatch => routes::problem(
            StatusCode::NOT_FOUND,
            "https://terminalq.local/problems/not-found",
            "Not found",
            "The requested resource is not available.",
            "room_not_found",
            instance,
        ),
        SubmissionError::IdempotencyConflict => conflict(instance, "conflicting_idempotency_key"),
        SubmissionError::StaleRevision { .. } => conflict(instance, "stale_revision"),
        SubmissionError::InvalidRequest => routes::validation(
            instance,
            "$request",
            "invalid_format",
            "Request identifiers or revision are outside accepted bounds.",
        ),
        SubmissionError::SyntheticModeRequired
        | SubmissionError::Persistence(MutationError::Storage(_)) => routes::problem(
            StatusCode::SERVICE_UNAVAILABLE,
            "https://terminalq.local/problems/unavailable",
            "Service unavailable",
            "The store is temporarily unavailable.",
            "store_unavailable",
            instance,
        ),
        SubmissionError::SnapshotNotFound
        | SubmissionError::Script(_)
        | SubmissionError::Persistence(_) => routes::internal_problem(instance),
    }
}

fn conflict(instance: &str, code: &'static str) -> Response {
    routes::problem(
        StatusCode::CONFLICT,
        "https://terminalq.local/problems/submission-conflict",
        "Conflict",
        "The submission could not be accepted because of a conflict.",
        code,
        instance,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_validation_matches_the_contract_bounds() {
        let request = SubmissionRequest {
            prompt: NIGHT_WIRE_STARTER_PROMPT.to_string(),
            idempotency_key: "night-wire:0001".to_string(),
            expected_revision: Some(ExpectedRevision::FitsU64(0)),
        };
        assert_eq!(request.validate(), Ok(()));

        for key in ["short", "-leading1", "contains space"] {
            let mut invalid = request.clone();
            invalid.idempotency_key = key.to_string();
            assert_eq!(
                invalid.validate(),
                Err(SubmissionRequestError::IdempotencyKey)
            );
        }
    }

    #[test]
    fn arbitrary_size_revision_literals_parse_without_overflow() {
        let fits = serde_json::from_str::<SubmissionRequest>(&format!(
            r#"{{"prompt":{prompt:?},"idempotency_key":"night-wire:0001","expected_revision":18446744073709551615}}"#,
            prompt = NIGHT_WIRE_STARTER_PROMPT,
        ))
        .expect("u64 maximum revision");
        assert_eq!(
            fits.expected_revision,
            Some(ExpectedRevision::FitsU64(u64::MAX))
        );

        for literal in [
            "18446744073709551616",
            "10000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
        ] {
            let over = serde_json::from_str::<SubmissionRequest>(&format!(
                r#"{{"prompt":{prompt:?},"idempotency_key":"night-wire:0001","expected_revision":{literal}}}"#,
                prompt = NIGHT_WIRE_STARTER_PROMPT,
            ))
            .expect("arbitrary-size integer literal");
            assert_eq!(over.expected_revision, Some(ExpectedRevision::AboveU64));
        }

        for literal in ["-18446744073709551616", "18446744073709551616.5"] {
            let rejected = serde_json::from_str::<SubmissionRequest>(&format!(
                r#"{{"prompt":{prompt:?},"idempotency_key":"night-wire:0001","expected_revision":{literal}}}"#,
                prompt = NIGHT_WIRE_STARTER_PROMPT,
            ));
            assert!(rejected.is_err(), "{literal}");
        }
    }

    #[test]
    fn explicit_null_revision_is_rejected_while_omission_is_allowed() {
        let omitted: SubmissionRequest = serde_json::from_value(serde_json::json!({
            "prompt": NIGHT_WIRE_STARTER_PROMPT,
            "idempotency_key": "night-wire:0001"
        }))
        .expect("omitted optional revision");
        assert_eq!(omitted.expected_revision, None);
        let explicit_null = serde_json::from_value::<SubmissionRequest>(serde_json::json!({
            "prompt": NIGHT_WIRE_STARTER_PROMPT,
            "idempotency_key": "night-wire:0001",
            "expected_revision": null
        }));
        assert!(explicit_null.is_err());
    }
}
