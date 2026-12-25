//! Authenticated transport for the scripted Night Wire submission operation.

use crate::auth::AuthState;
use crate::night_wire_mandate::{MandateUpdateRequest, handle_update_mandate};
use crate::routes;
use axum::extract::rejection::{JsonRejection, PathRejection};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use serde::{Deserialize, Deserializer};
use serde_json::value::RawValue;
use std::collections::BTreeSet;
use terminalq_domain::identity::PrincipalId;
use terminalq_runtime::night_wire_desk::{DeskSubmissionCommand, extract_mentioned_principal_ids};
use terminalq_runtime::submission::{SubmissionCommand, SubmissionError};
use terminalq_store::preferences::{PreferenceError, PreferenceStore};
use terminalq_store::startup::SEED_ROOM_ID;
use terminalq_store::tx::MutationError;

pub use terminalq_runtime::night_wire::{SubmissionResult, SubmissionStatus};
pub use terminalq_runtime::submission::{
    NIGHT_WIRE_STARTER_PROMPT, NightWireSubmissionService, SyntheticSubmissionStore,
    UNSUPPORTED_SCOPE_EXPLANATION,
};

pub(crate) const INVALID_REVISION_MARKER: &str =
    "expected_revision must be a non-negative integer when present";
const INVALID_STARTER_ID_TYPE_MARKER: &str = "starter_id must be a string or null when present";
const INVALID_ADDRESSED_PRINCIPALS_TYPE_MARKER: &str =
    "addressed_principal_ids must be an array of strings when present";

const KNOWN_NIGHT_WIRE_STARTERS: [&str; 3] =
    ["str_aapl_earnings", "str_portfolio_drift", "str_nvda_print"];

const KNOWN_NIGHT_WIRE_SPECIALISTS: [&str; 5] = [
    "prn_atlas_bot",
    "prn_mara_bot",
    "prn_vigil_bot",
    "prn_quill_bot",
    "prn_ledger_bot",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExpectedRevision {
    FitsU64(u64),
    AboveU64,
}

impl ExpectedRevision {
    pub(crate) const fn unmatchable_guard(self) -> u64 {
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
    #[serde(default, deserialize_with = "deserialize_nullable_starter_id")]
    pub starter_id: Option<String>,
    #[serde(
        default,
        deserialize_with = "deserialize_non_null_addressed_principals"
    )]
    pub addressed_principal_ids: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
enum PresentNullableString {
    #[default]
    Omitted,
    Present(Option<String>),
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct SubmissionRequestWire {
    prompt: String,
    idempotency_key: String,
    #[serde(default, deserialize_with = "deserialize_non_null_revision")]
    expected_revision: Option<ExpectedRevision>,
    #[serde(default, deserialize_with = "deserialize_present_nullable_starter_id")]
    starter_id: PresentNullableString,
    #[serde(
        default,
        deserialize_with = "deserialize_non_null_addressed_principals"
    )]
    addressed_principal_ids: Option<Vec<String>>,
}

impl SubmissionRequestWire {
    fn into_request(self) -> (SubmissionRequest, bool) {
        let (starter_id, starter_id_explicit) = match self.starter_id {
            PresentNullableString::Omitted => (None, false),
            PresentNullableString::Present(value) => (value, true),
        };
        (
            SubmissionRequest {
                prompt: self.prompt,
                idempotency_key: self.idempotency_key,
                expected_revision: self.expected_revision,
                starter_id,
                addressed_principal_ids: self.addressed_principal_ids,
            },
            starter_id_explicit,
        )
    }
}

pub(crate) fn deserialize_non_null_revision<'de, D>(
    deserializer: D,
) -> Result<Option<ExpectedRevision>, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = Box::<RawValue>::deserialize(deserializer)?;
    parse_revision_literal(raw.get())
        .map(Some)
        .ok_or_else(|| serde::de::Error::custom(INVALID_REVISION_MARKER))
}

fn deserialize_nullable_starter_id<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer)
        .map_err(|_| serde::de::Error::custom(INVALID_STARTER_ID_TYPE_MARKER))
}

fn deserialize_present_nullable_starter_id<'de, D>(
    deserializer: D,
) -> Result<PresentNullableString, D::Error>
where
    D: Deserializer<'de>,
{
    deserialize_nullable_starter_id(deserializer).map(PresentNullableString::Present)
}

fn deserialize_non_null_addressed_principals<'de, D>(
    deserializer: D,
) -> Result<Option<Vec<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    Vec::<String>::deserialize(deserializer)
        .map(Some)
        .map_err(|_| serde::de::Error::custom(INVALID_ADDRESSED_PRINCIPALS_TYPE_MARKER))
}

/// Accepts the mathematically exact non-negative integers of the JSON number
/// grammar, including `-0`, `1.0` and `1e0`. Fractional or negative non-zero
/// values are rejected, while exact integers above `u64::MAX` map to
/// [`ExpectedRevision::AboveU64`] so the runtime reports stale revision without
/// overflowing during deserialization.
fn parse_revision_literal(literal: &str) -> Option<ExpectedRevision> {
    let bytes = literal.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let mut index = 0;
    let negative = if bytes[0] == b'-' {
        index = 1;
        true
    } else {
        false
    };

    let integer_start = index;
    if index >= bytes.len() || !bytes[index].is_ascii_digit() {
        return None;
    }
    if bytes[index] == b'0' {
        index += 1;
        if index < bytes.len() && bytes[index].is_ascii_digit() {
            return None;
        }
    } else {
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
    }
    let integer_end = index;

    let mut fraction_start = index;
    let mut fraction_end = index;
    if index < bytes.len() && bytes[index] == b'.' {
        index += 1;
        fraction_start = index;
        if index >= bytes.len() || !bytes[index].is_ascii_digit() {
            return None;
        }
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
        fraction_end = index;
    }

    let mut exponent = 0_i128;
    if index < bytes.len() && matches!(bytes[index], b'e' | b'E') {
        index += 1;
        let exponent_negative = if index < bytes.len() && matches!(bytes[index], b'+' | b'-') {
            let negative = bytes[index] == b'-';
            index += 1;
            negative
        } else {
            false
        };
        if index >= bytes.len() || !bytes[index].is_ascii_digit() {
            return None;
        }
        let mut magnitude = 0_i128;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            let digit = i128::from(bytes[index] - b'0');
            magnitude = magnitude.saturating_mul(10).saturating_add(digit);
            index += 1;
        }
        exponent = if exponent_negative {
            -magnitude
        } else {
            magnitude
        };
    }
    if index != bytes.len() {
        return None;
    }

    let mut digits =
        Vec::with_capacity((integer_end - integer_start) + (fraction_end - fraction_start));
    digits.extend_from_slice(&bytes[integer_start..integer_end]);
    if fraction_end > fraction_start {
        digits.extend_from_slice(&bytes[fraction_start..fraction_end]);
    }
    let Some(first_nonzero) = digits.iter().position(|&byte| byte != b'0') else {
        return Some(ExpectedRevision::FitsU64(0));
    };
    if negative {
        return None;
    }
    let last_nonzero = digits
        .iter()
        .rposition(|&byte| byte != b'0')
        .expect("a nonzero digit exists");
    let integer_length = integer_end - integer_start;
    let decimal_point = (integer_length as i128).saturating_add(exponent);
    if (last_nonzero as i128) >= decimal_point {
        return None;
    }
    let integer_digits = decimal_point - (first_nonzero as i128);
    if integer_digits > 20 {
        return Some(ExpectedRevision::AboveU64);
    }
    let integer_digits = usize::try_from(integer_digits).ok()?;
    let significant = &digits[first_nonzero..=last_nonzero];
    let trailing_zeros = integer_digits
        .checked_sub(significant.len())
        .expect("integer digit count covers significant digits");
    let mut representation = String::with_capacity(integer_digits);
    representation.push_str(std::str::from_utf8(significant).ok()?);
    for _ in 0..trailing_zeros {
        representation.push('0');
    }
    Some(match representation.parse::<u64>() {
        Ok(value) => ExpectedRevision::FitsU64(value),
        Err(_) => ExpectedRevision::AboveU64,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmissionRequestError {
    PromptLength,
    IdempotencyKey,
    StarterIdFormat,
    StarterIdUnknown,
    AddressedPrincipalFormat,
    AddressedPrincipalDuplicate,
    AddressedPrincipalUnknown,
}

impl std::fmt::Display for SubmissionRequestError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PromptLength => formatter.write_str("prompt must contain 1 to 4000 characters"),
            Self::IdempotencyKey => formatter
                .write_str("idempotency_key must contain 8 to 128 contract-safe characters"),
            Self::StarterIdFormat => {
                formatter.write_str("starter_id must match the contract identifier format")
            }
            Self::StarterIdUnknown => {
                formatter.write_str("starter_id is not recognized for this room")
            }
            Self::AddressedPrincipalFormat => formatter
                .write_str("addressed_principal_ids items must match contract identifier format"),
            Self::AddressedPrincipalDuplicate => {
                formatter.write_str("addressed_principal_ids must not contain duplicates")
            }
            Self::AddressedPrincipalUnknown => formatter
                .write_str("addressed_principal_ids must reference recognized room specialists"),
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
        if let Some(starter_id) = self.starter_id.as_deref() {
            if !is_contract_identifier(starter_id) {
                return Err(SubmissionRequestError::StarterIdFormat);
            }
            if !KNOWN_NIGHT_WIRE_STARTERS.contains(&starter_id) {
                return Err(SubmissionRequestError::StarterIdUnknown);
            }
        }
        if let Some(addressed) = self.addressed_principal_ids.as_deref() {
            let mut seen = BTreeSet::new();
            for principal_id in addressed {
                if !is_contract_identifier(principal_id) {
                    return Err(SubmissionRequestError::AddressedPrincipalFormat);
                }
                if !seen.insert(principal_id.as_str()) {
                    return Err(SubmissionRequestError::AddressedPrincipalDuplicate);
                }
                if !KNOWN_NIGHT_WIRE_SPECIALISTS.contains(&principal_id.as_str()) {
                    return Err(SubmissionRequestError::AddressedPrincipalUnknown);
                }
            }
        }
        Ok(())
    }
}

pub(crate) fn valid_idempotency_key(value: &str) -> bool {
    (8..=128).contains(&value.len())
        && value.bytes().enumerate().all(|(index, byte)| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' => true,
            b'_' | b'.' | b':' | b'-' => index > 0,
            _ => false,
        })
}

pub(crate) fn is_contract_identifier(value: &str) -> bool {
    if value.len() > 128 {
        return false;
    }
    let Some((prefix, suffix)) = value.split_once('_') else {
        return false;
    };
    let valid_prefix = prefix
        .bytes()
        .next()
        .is_some_and(|first| first.is_ascii_lowercase())
        && prefix
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit());
    let valid_suffix = suffix
        .bytes()
        .next()
        .is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit())
        && suffix.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'_' | b'-')
        });
    valid_prefix && valid_suffix
}

fn looks_like_night_wire_desk_prompt(prompt: &str) -> bool {
    if !extract_mentioned_principal_ids(prompt).is_empty() {
        return true;
    }
    let lowered = prompt.trim().to_ascii_lowercase();
    if lowered.contains("target mix") {
        return true;
    }
    let mut has_allocation = false;
    let mut has_mandate = false;
    for word in lowered.split(|ch: char| !ch.is_ascii_alphanumeric()) {
        match word {
            "aapl" | "apple" | "nvda" | "nvidia" | "drift" | "drifted" | "rebalance"
            | "rebalancing" => return true,
            "allocation" => has_allocation = true,
            "mandate" => has_mandate = true,
            _ => {}
        }
    }
    has_allocation && has_mandate
}

pub(crate) fn safe_room_instance(room_id: &str, operation: &str) -> String {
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
    preferences: Option<PreferenceStore>,
}

pub(crate) fn router(
    auth: AuthState,
    service: Option<NightWireSubmissionService>,
    preferences: Option<PreferenceStore>,
) -> Router {
    let includes_snapshot = service.is_some();
    let router = Router::new()
        .route("/api/v1/rooms/{room_id}/submissions", post(submit))
        .route("/api/v1/rooms/{room_id}/mandate", patch(update_mandate));
    let router = if includes_snapshot {
        router.route("/api/v1/rooms/{room_id}/snapshot", get(snapshot))
    } else {
        router
    };
    router.with_state(SubmissionRouteState {
        auth,
        service,
        preferences,
    })
}

async fn update_mandate(
    State(state): State<SubmissionRouteState>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
    payload: Result<Json<MandateUpdateRequest>, JsonRejection>,
) -> Response {
    handle_update_mandate(
        &state.auth,
        state.service.as_ref(),
        path,
        uri,
        headers,
        payload,
    )
    .await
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
    let parsed_room_id = match routes::parse_contract_room_id(&room_id) {
        Ok(room_id) => room_id,
        Err(_) => return invalid_room_problem(instance, "invalid_identifier"),
    };
    if uri.query().is_some() {
        return routes::validation(
            instance,
            "$query",
            "not_allowed",
            "Query parameters are not allowed for this operation.",
        );
    }
    if room_id == SEED_ROOM_ID {
        let Some(service) = state.service.as_ref() else {
            return submission_problem(instance, SubmissionError::SyntheticModeRequired);
        };
        return match service
            .room_snapshot(&room_id, session.principal.principal_id)
            .await
        {
            Ok(snapshot) => routes::json_response(StatusCode::OK, snapshot),
            Err(error) => snapshot_submission_problem(instance, error),
        };
    }

    let Some(preferences) = state.preferences.as_ref() else {
        return room_not_found(instance);
    };
    let principal = match PrincipalId::parse(session.principal.principal_id) {
        Ok(principal) => principal,
        Err(_) => return room_not_found(instance),
    };
    match preferences
        .authorized_room_snapshot(&principal, &parsed_room_id)
        .await
    {
        Ok(Some(snapshot)) => routes::json_response(StatusCode::OK, snapshot),
        Ok(None) => room_not_found(instance),
        Err(error) => snapshot_preference_error(instance, error),
    }
}

async fn submit(
    State(state): State<SubmissionRouteState>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
    payload: Result<Json<SubmissionRequestWire>, JsonRejection>,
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
    let (request, starter_id_explicit) = match payload {
        Ok(Json(wire)) => wire.into_request(),
        Err(rejection) => return submission_json_rejection_problem(instance, &rejection),
    };
    if let Err(error) = request.validate() {
        return request_validation_problem(instance, error);
    }

    let Some(service) = state.service.as_ref() else {
        return submission_problem(instance, SubmissionError::SyntheticModeRequired);
    };

    let use_desk_runtime = if room_id != SEED_ROOM_ID {
        false
    } else if starter_id_explicit
        || request.addressed_principal_ids.is_some()
        || looks_like_night_wire_desk_prompt(&request.prompt)
    {
        true
    } else {
        match service
            .room_snapshot(&room_id, session.principal.principal_id)
            .await
        {
            Ok(snapshot) => snapshot.starters.is_some(),
            Err(error) => return submission_problem(instance, error),
        }
    };

    if use_desk_runtime {
        let command = DeskSubmissionCommand {
            room_id,
            actor_principal_id: session.principal.principal_id.to_string(),
            prompt: request.prompt,
            idempotency_key: request.idempotency_key,
            expected_revision: request
                .expected_revision
                .map(ExpectedRevision::unmatchable_guard),
            starter_id: request.starter_id,
            addressed_principal_ids: request.addressed_principal_ids.unwrap_or_default(),
        };
        return match service.submit_desk(command).await {
            Ok(result) => routes::json_response(StatusCode::OK, result),
            Err(error) => submission_problem(instance, error),
        };
    }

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

fn submission_json_rejection_problem(instance: &str, rejection: &JsonRejection) -> Response {
    let text = rejection.body_text();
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
    if text.contains(INVALID_STARTER_ID_TYPE_MARKER) {
        return routes::validation(
            instance,
            "starter_id",
            "invalid_type",
            "Starter identifier must be a string or null when present.",
        );
    }
    if text.contains(INVALID_ADDRESSED_PRINCIPALS_TYPE_MARKER) {
        return routes::validation(
            instance,
            "addressed_principal_ids",
            "invalid_type",
            "Addressed principal identifiers must be an array of strings when present.",
        );
    }
    routes::validation(
        instance,
        "$body",
        "invalid_json",
        "A valid JSON request body is required.",
    )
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
        SubmissionRequestError::StarterIdFormat => routes::validation(
            instance,
            "starter_id",
            "invalid_identifier",
            "Starter identifier format is invalid.",
        ),
        SubmissionRequestError::StarterIdUnknown => routes::validation(
            instance,
            "starter_id",
            "unknown_starter",
            "Starter identifier is not recognized for this room.",
        ),
        SubmissionRequestError::AddressedPrincipalFormat => routes::validation(
            instance,
            "addressed_principal_ids",
            "invalid_identifier",
            "Addressed principal identifier format is invalid.",
        ),
        SubmissionRequestError::AddressedPrincipalDuplicate => routes::validation(
            instance,
            "addressed_principal_ids",
            "duplicate_items",
            "Addressed principal identifiers must be unique.",
        ),
        SubmissionRequestError::AddressedPrincipalUnknown => routes::validation(
            instance,
            "addressed_principal_ids",
            "unknown_principal",
            "Addressed principal identifier is not a recognized specialist.",
        ),
    }
}

fn snapshot_submission_problem(instance: &str, error: SubmissionError) -> Response {
    match error {
        SubmissionError::ActorNotRoomMember | SubmissionError::RoomNotFound => {
            room_not_found(instance)
        }
        other => submission_problem(instance, other),
    }
}

fn room_not_found(instance: &str) -> Response {
    routes::problem(
        StatusCode::NOT_FOUND,
        "https://terminalq.local/problems/not-found",
        "Not found",
        "The requested resource is not available.",
        "room_not_found",
        instance,
    )
}

fn snapshot_preference_error(instance: &str, error: PreferenceError) -> Response {
    match error {
        PreferenceError::RoomNotFound | PreferenceError::RoomForbidden => room_not_found(instance),
        _ => routes::problem(
            StatusCode::SERVICE_UNAVAILABLE,
            "https://terminalq.local/problems/unavailable",
            "Service unavailable",
            "The store is temporarily unavailable.",
            "store_unavailable",
            instance,
        ),
    }
}

fn submission_problem(instance: &str, error: SubmissionError) -> Response {
    match error {
        SubmissionError::ActorNotRoomMember => routes::forbidden("forbidden", instance),
        SubmissionError::RoomNotFound | SubmissionError::RoomMismatch => room_not_found(instance),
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
            starter_id: None,
            addressed_principal_ids: None,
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

        let mut bad_starter = request.clone();
        bad_starter.starter_id = Some("BAD-STARTER".to_string());
        assert_eq!(
            bad_starter.validate(),
            Err(SubmissionRequestError::StarterIdFormat)
        );

        bad_starter.starter_id = Some("str_unknown_case".to_string());
        assert_eq!(
            bad_starter.validate(),
            Err(SubmissionRequestError::StarterIdUnknown)
        );

        let mut dup_addressed = request.clone();
        dup_addressed.addressed_principal_ids =
            Some(vec!["prn_vigil_bot".into(), "prn_vigil_bot".into()]);
        assert_eq!(
            dup_addressed.validate(),
            Err(SubmissionRequestError::AddressedPrincipalDuplicate)
        );

        let mut unknown_addressed = request;
        unknown_addressed.addressed_principal_ids = Some(vec!["prn_unknown_bot".into()]);
        assert_eq!(
            unknown_addressed.validate(),
            Err(SubmissionRequestError::AddressedPrincipalUnknown)
        );
    }

    #[test]
    fn arbitrary_size_revision_literals_parse_without_overflow() {
        let parse = |literal: &str| {
            serde_json::from_str::<SubmissionRequest>(&format!(
                r#"{{"prompt":{prompt:?},"idempotency_key":"night-wire:0001","expected_revision":{literal}}}"#,
                prompt = NIGHT_WIRE_STARTER_PROMPT,
            ))
        };
        let fits = parse("18446744073709551615").expect("u64 maximum revision");
        assert_eq!(
            fits.expected_revision,
            Some(ExpectedRevision::FitsU64(u64::MAX))
        );

        for literal in [
            "18446744073709551616",
            "18446744073709551616e0",
            "1e100",
            "10000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
        ] {
            let over = parse(literal).expect("arbitrary-size integer literal");
            assert_eq!(over.expected_revision, Some(ExpectedRevision::AboveU64));
        }

        for (literal, expected) in [
            ("-0", 0_u64),
            ("-0.0", 0),
            ("0.000", 0),
            ("0e-100", 0),
            ("1.0", 1),
            ("1e0", 1),
            ("1E+0", 1),
            ("10e-1", 1),
            ("100e-2", 1),
            ("1e2", 100),
            ("18446744073709551615.0", u64::MAX),
        ] {
            let parsed = parse(literal).unwrap_or_else(|error| panic!("{literal}: {error}"));
            assert_eq!(
                parsed.expected_revision,
                Some(ExpectedRevision::FitsU64(expected)),
                "{literal}"
            );
        }

        for literal in [
            "-1",
            "-1.0",
            "-18446744073709551616",
            "-0.1",
            "1.5",
            "1.0001",
            "1e-1",
            "1e-100",
            "1.0e-1",
            "18446744073709551616.5",
        ] {
            assert!(parse(literal).is_err(), "{literal}");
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
