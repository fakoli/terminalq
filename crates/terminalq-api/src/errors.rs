//! RFC 9457 Problem Details contract types, safe-text invariants and Axum responses.
//!
//! All HTTP error responses produced by the API crate serialize through this
//! module so HTTP status, `application/problem+json` content type,
//! `Cache-Control: no-store`, stable machine-readable codes and non-echoing
//! safe text remain locked to `contracts/openapi.yaml`.

use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, X_CONTENT_TYPE_OPTIONS};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use serde::ser::Serializer;
use std::fmt;

/// RFC 9457 media type required on every failed API response.
pub const PROBLEM_MEDIA_TYPE: &str = "application/problem+json";

/// Cache-Control header value required on every failed API response.
pub const CACHE_CONTROL_NO_STORE: &str = "no-store";

/// Safe fallback instance URI when an incoming request path is unrecognized or invalid.
pub const PROBLEM_FALLBACK_INSTANCE: &str = "/unknown";

/// Safe fallback field identifier when a caller supplies an invalid field name.
pub const PROBLEM_SAFE_DEFAULT_FIELD: &str = "$body";

/// Safe fallback field validation code when a caller supplies an invalid code.
pub const PROBLEM_SAFE_DEFAULT_FIELD_CODE: &str = "invalid_value";

/// Safe fallback field validation message that never echoes sensitive input.
pub const PROBLEM_SAFE_DEFAULT_FIELD_MESSAGE: &str = "Field validation failed.";

/// Maximum length in Unicode scalar values for `Problem.title`.
pub const MAX_PROBLEM_TITLE_CHARS: usize = 120;

/// Maximum length in Unicode scalar values for `Problem.detail` and `ProblemFieldError.message`.
pub const MAX_PROBLEM_TEXT_CHARS: usize = 240;

/// Maximum length in bytes for `ProblemFieldError.field`.
pub const MAX_PROBLEM_FIELD_BYTES: usize = 120;

/// Maximum length in bytes for `Problem.instance`.
pub const MAX_PROBLEM_INSTANCE_BYTES: usize = 240;

/// Frozen OpenAPI `type` URIs for the 9 v1 Problem variants.
pub const PROBLEM_SAFE_TYPE_VALIDATION: &str = "https://terminalq.local/problems/validation-error";
pub const PROBLEM_SAFE_TYPE_UNAUTHORIZED: &str = "https://terminalq.local/problems/unauthorized";
pub const PROBLEM_SAFE_TYPE_BOOTSTRAP_UNAUTHORIZED: &str =
    "https://terminalq.local/problems/bootstrap-unauthorized";
pub const PROBLEM_SAFE_TYPE_FORBIDDEN: &str = "https://terminalq.local/problems/forbidden";
pub const PROBLEM_SAFE_TYPE_NOT_FOUND: &str = "https://terminalq.local/problems/not-found";
pub const PROBLEM_SAFE_TYPE_SUBMISSION_CONFLICT: &str =
    "https://terminalq.local/problems/submission-conflict";
pub const PROBLEM_SAFE_TYPE_STALE_REVISION_CONFLICT: &str =
    "https://terminalq.local/problems/stale-revision-conflict";
pub const PROBLEM_SAFE_TYPE_INTERNAL: &str = "https://terminalq.local/problems/internal-error";
pub const PROBLEM_SAFE_TYPE_UNAVAILABLE: &str = "https://terminalq.local/problems/unavailable";

/// Frozen OpenAPI `title` strings for the 9 v1 Problem variants.
pub const PROBLEM_SAFE_TITLE_VALIDATION: &str = "Validation failed";
pub const PROBLEM_SAFE_TITLE_UNAUTHORIZED: &str = "Unauthorized";
pub const PROBLEM_SAFE_TITLE_BOOTSTRAP_UNAUTHORIZED: &str = "Unauthorized";
pub const PROBLEM_SAFE_TITLE_FORBIDDEN: &str = "Forbidden";
pub const PROBLEM_SAFE_TITLE_NOT_FOUND: &str = "Not found";
pub const PROBLEM_SAFE_TITLE_SUBMISSION_CONFLICT: &str = "Conflict";
pub const PROBLEM_SAFE_TITLE_STALE_REVISION_CONFLICT: &str = "Conflict";
pub const PROBLEM_SAFE_TITLE_INTERNAL: &str = "Internal error";
pub const PROBLEM_SAFE_TITLE_UNAVAILABLE: &str = "Service unavailable";

/// Frozen OpenAPI `detail` strings for the 9 v1 Problem variants.
pub const PROBLEM_SAFE_DETAIL_VALIDATION: &str =
    "Request validation failed; field identifiers and safe messages are listed in errors.";
pub const PROBLEM_SAFE_DETAIL_UNAUTHORIZED: &str = "A valid application session is required.";
pub const PROBLEM_SAFE_DETAIL_BOOTSTRAP_UNAUTHORIZED: &str =
    "Bootstrap exchange failed; no credential was issued.";
pub const PROBLEM_SAFE_DETAIL_FORBIDDEN: &str =
    "Request host, origin or authorization is not permitted.";
pub const PROBLEM_SAFE_DETAIL_NOT_FOUND: &str = "The requested resource is not available.";
pub const PROBLEM_SAFE_DETAIL_SUBMISSION_CONFLICT: &str =
    "The submission could not be accepted because of a conflict.";
pub const PROBLEM_SAFE_DETAIL_STALE_REVISION_CONFLICT: &str = "The preferences revision is stale.";
pub const PROBLEM_SAFE_DETAIL_INTERNAL: &str = "An internal error occurred.";
pub const PROBLEM_SAFE_DETAIL_UNAVAILABLE: &str = "The store is temporarily unavailable.";

/// Case-insensitive forbidden terms matching the OpenAPI `Problem.*.pattern` lookaheads.
const FORBIDDEN_TEXT_SUBSTRINGS: [&str; 5] = ["secret", "token", "password", "cookie", "bearer"];

/// Case-insensitive forbidden whitespace-separated phrases matching `Problem.*.pattern`.
const FORBIDDEN_TEXT_PHRASES: [(&str, &str); 2] = [("submitted", "value"), ("value", "was")];

/// Static fallback JSON body for an internal error if dynamic serialization ever fails.
const FALLBACK_INTERNAL_JSON: &str = "{\"type\":\"https://terminalq.local/problems/internal-error\",\"title\":\"Internal error\",\"status\":500,\"detail\":\"An internal error occurred.\",\"code\":\"internal_error\",\"instance\":\"/unknown\"}";

/// Validation error returned when constructing a strict RFC 9457 contract value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProblemContractError {
    EmptyValidationErrors,
    InvalidFieldName,
    InvalidFieldCode,
    UnsafeText,
    InvalidInstance,
    InvalidVariantTuple,
    StatusMismatch,
    UnexpectedErrorsField,
    MissingRequiredField,
    InvalidFieldType,
    UnexpectedExtraField,
}

impl fmt::Display for ProblemContractError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyValidationErrors => {
                f.write_str("validation problem must include at least one field error")
            }
            Self::InvalidFieldName => f.write_str("problem field name violates contract pattern"),
            Self::InvalidFieldCode => f.write_str("problem field code violates contract pattern"),
            Self::UnsafeText => f.write_str("problem text violates safe-text contract invariants"),
            Self::InvalidInstance => f.write_str("problem instance violates contract pattern"),
            Self::InvalidVariantTuple => {
                f.write_str("problem fields do not match a declared v1 problem variant")
            }
            Self::StatusMismatch => {
                f.write_str("problem status field does not match HTTP response status")
            }
            Self::UnexpectedErrorsField => {
                f.write_str("non-validation problem must not include errors field")
            }
            Self::MissingRequiredField => {
                f.write_str("problem payload is missing a required field")
            }
            Self::InvalidFieldType => {
                f.write_str("problem payload contains a field with an invalid JSON type")
            }
            Self::UnexpectedExtraField => {
                f.write_str("problem payload contains an undeclared property")
            }
        }
    }
}

impl std::error::Error for ProblemContractError {}

/// Allowed machine-readable codes for `BootstrapUnauthorizedProblem` (HTTP 401).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootstrapUnauthorizedCode {
    Unauthorized,
    InvalidBootstrapSecret,
}

impl BootstrapUnauthorizedCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unauthorized => "unauthorized",
            Self::InvalidBootstrapSecret => "invalid_bootstrap_secret",
        }
    }

    pub fn parse(code: &str) -> Option<Self> {
        match code {
            "unauthorized" => Some(Self::Unauthorized),
            "invalid_bootstrap_secret" => Some(Self::InvalidBootstrapSecret),
            _ => None,
        }
    }
}

/// Allowed machine-readable codes for `ForbiddenProblem` (HTTP 403).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForbiddenCode {
    ForbiddenHost,
    ForbiddenOrigin,
    Forbidden,
}

impl ForbiddenCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ForbiddenHost => "forbidden_host",
            Self::ForbiddenOrigin => "forbidden_origin",
            Self::Forbidden => "forbidden",
        }
    }

    pub fn parse(code: &str) -> Option<Self> {
        match code {
            "forbidden_host" => Some(Self::ForbiddenHost),
            "forbidden_origin" => Some(Self::ForbiddenOrigin),
            "forbidden" => Some(Self::Forbidden),
            _ => None,
        }
    }
}

/// Allowed machine-readable codes for `NotFoundProblem` (HTTP 404).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotFoundCode {
    RoomNotFound,
    NotFound,
}

impl NotFoundCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RoomNotFound => "room_not_found",
            Self::NotFound => "not_found",
        }
    }

    pub fn parse(code: &str) -> Option<Self> {
        match code {
            "room_not_found" => Some(Self::RoomNotFound),
            "not_found" => Some(Self::NotFound),
            _ => None,
        }
    }
}

/// Allowed machine-readable codes for `SubmissionConflictProblem` (HTTP 409).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmissionConflictCode {
    ConflictingIdempotencyKey,
    StaleRevision,
}

impl SubmissionConflictCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ConflictingIdempotencyKey => "conflicting_idempotency_key",
            Self::StaleRevision => "stale_revision",
        }
    }

    pub fn parse(code: &str) -> Option<Self> {
        match code {
            "conflicting_idempotency_key" => Some(Self::ConflictingIdempotencyKey),
            "stale_revision" => Some(Self::StaleRevision),
            _ => None,
        }
    }
}

/// A validated, non-echoing field-level validation failure (`ProblemFieldError`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProblemFieldError {
    field: String,
    code: String,
    message: String,
}

impl ProblemFieldError {
    /// Constructs a `ProblemFieldError`, rejecting invalid field names, invalid codes
    /// or messages that violate the safe-text non-echoing contract.
    pub fn new(
        field: impl AsRef<str>,
        code: impl AsRef<str>,
        message: impl AsRef<str>,
    ) -> Result<Self, ProblemContractError> {
        let field = field.as_ref();
        let code = code.as_ref();
        let message = message.as_ref();
        if !is_valid_field_name(field) {
            return Err(ProblemContractError::InvalidFieldName);
        }
        if !is_valid_problem_code(code) {
            return Err(ProblemContractError::InvalidFieldCode);
        }
        if !is_safe_problem_text(message, MAX_PROBLEM_TEXT_CHARS) {
            return Err(ProblemContractError::UnsafeText);
        }
        Ok(Self {
            field: field.to_owned(),
            code: code.to_owned(),
            message: message.to_owned(),
        })
    }

    /// Constructs a contract-safe `ProblemFieldError`, replacing any invalid or
    /// unsafe component with fixed safe constants so sensitive input is never echoed.
    pub fn sanitized(field: &str, code: &str, message: &str) -> Self {
        let safe_field = if is_valid_field_name(field) {
            field
        } else {
            PROBLEM_SAFE_DEFAULT_FIELD
        };
        let safe_code = if is_valid_problem_code(code) {
            code
        } else {
            PROBLEM_SAFE_DEFAULT_FIELD_CODE
        };
        let safe_message = if is_safe_problem_text(message, MAX_PROBLEM_TEXT_CHARS) {
            message
        } else {
            PROBLEM_SAFE_DEFAULT_FIELD_MESSAGE
        };
        Self {
            field: safe_field.to_owned(),
            code: safe_code.to_owned(),
            message: safe_message.to_owned(),
        }
    }

    pub fn field(&self) -> &str {
        &self.field
    }

    pub fn code(&self) -> &str {
        &self.code
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

/// Closed set of all 9 concrete v1 RFC 9457 Problem variants from `contracts/openapi.yaml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProblemVariant {
    Validation { errors: Vec<ProblemFieldError> },
    Unauthorized,
    BootstrapUnauthorized(BootstrapUnauthorizedCode),
    Forbidden(ForbiddenCode),
    NotFound(NotFoundCode),
    SubmissionConflict(SubmissionConflictCode),
    StaleRevisionConflict,
    Internal,
    Unavailable,
}

/// Contract-locked RFC 9457 problem response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProblemDetails {
    variant: ProblemVariant,
    instance: String,
}

impl ProblemDetails {
    /// Builds a strict `ValidationProblem` (HTTP 400), failing closed if `errors` is
    /// empty or `instance` violates the OpenAPI `instance` pattern.
    pub fn try_validation(
        instance: &str,
        errors: Vec<ProblemFieldError>,
    ) -> Result<Self, ProblemContractError> {
        if errors.is_empty() {
            return Err(ProblemContractError::EmptyValidationErrors);
        }
        if !is_valid_problem_instance(instance) {
            return Err(ProblemContractError::InvalidInstance);
        }
        Ok(Self {
            variant: ProblemVariant::Validation { errors },
            instance: instance.to_owned(),
        })
    }

    /// Builds a `ValidationProblem` (HTTP 400) for HTTP handlers, sanitizing
    /// `instance` and falling back to a safe field error if `errors` is empty.
    pub fn validation(instance: &str, errors: Vec<ProblemFieldError>) -> Self {
        let errors = if errors.is_empty() {
            vec![ProblemFieldError::sanitized(
                PROBLEM_SAFE_DEFAULT_FIELD,
                PROBLEM_SAFE_DEFAULT_FIELD_CODE,
                PROBLEM_SAFE_DEFAULT_FIELD_MESSAGE,
            )]
        } else {
            errors
        };
        Self {
            variant: ProblemVariant::Validation { errors },
            instance: sanitize_problem_instance(instance),
        }
    }

    /// Convenience helper for single-field validation failures in HTTP handlers.
    pub fn validation_field(instance: &str, field: &str, code: &str, message: &str) -> Self {
        Self::validation(
            instance,
            vec![ProblemFieldError::sanitized(field, code, message)],
        )
    }

    /// Builds an `UnauthorizedProblem` (HTTP 401).
    pub fn unauthorized(instance: &str) -> Self {
        Self {
            variant: ProblemVariant::Unauthorized,
            instance: sanitize_problem_instance(instance),
        }
    }

    /// Builds a `BootstrapUnauthorizedProblem` (HTTP 401).
    pub fn bootstrap_unauthorized(code: BootstrapUnauthorizedCode, instance: &str) -> Self {
        Self {
            variant: ProblemVariant::BootstrapUnauthorized(code),
            instance: sanitize_problem_instance(instance),
        }
    }

    /// Builds a `ForbiddenProblem` (HTTP 403).
    pub fn forbidden(code: ForbiddenCode, instance: &str) -> Self {
        Self {
            variant: ProblemVariant::Forbidden(code),
            instance: sanitize_problem_instance(instance),
        }
    }

    /// Builds a `NotFoundProblem` (HTTP 404).
    pub fn not_found(code: NotFoundCode, instance: &str) -> Self {
        Self {
            variant: ProblemVariant::NotFound(code),
            instance: sanitize_problem_instance(instance),
        }
    }

    /// Builds a `SubmissionConflictProblem` (HTTP 409).
    pub fn submission_conflict(code: SubmissionConflictCode, instance: &str) -> Self {
        Self {
            variant: ProblemVariant::SubmissionConflict(code),
            instance: sanitize_problem_instance(instance),
        }
    }

    /// Builds a `StaleRevisionConflictProblem` (HTTP 409).
    pub fn stale_revision_conflict(instance: &str) -> Self {
        Self {
            variant: ProblemVariant::StaleRevisionConflict,
            instance: sanitize_problem_instance(instance),
        }
    }

    /// Builds an `InternalProblem` (HTTP 500).
    pub fn internal(instance: &str) -> Self {
        Self {
            variant: ProblemVariant::Internal,
            instance: sanitize_problem_instance(instance),
        }
    }

    /// Builds an `UnavailableProblem` (HTTP 503).
    pub fn unavailable(instance: &str) -> Self {
        Self {
            variant: ProblemVariant::Unavailable,
            instance: sanitize_problem_instance(instance),
        }
    }

    /// Matches a non-validation contract tuple strictly against the 8 non-validation
    /// OpenAPI Problem variants.
    pub fn from_non_validation_parts(
        status: StatusCode,
        problem_type: &str,
        title: &str,
        detail: &str,
        code: &str,
        instance: &str,
    ) -> Result<Self, ProblemContractError> {
        let variant = match (status, problem_type, title, detail) {
            (
                StatusCode::UNAUTHORIZED,
                PROBLEM_SAFE_TYPE_UNAUTHORIZED,
                PROBLEM_SAFE_TITLE_UNAUTHORIZED,
                PROBLEM_SAFE_DETAIL_UNAUTHORIZED,
            ) if code == "unauthorized" => ProblemVariant::Unauthorized,
            (
                StatusCode::UNAUTHORIZED,
                PROBLEM_SAFE_TYPE_BOOTSTRAP_UNAUTHORIZED,
                PROBLEM_SAFE_TITLE_BOOTSTRAP_UNAUTHORIZED,
                PROBLEM_SAFE_DETAIL_BOOTSTRAP_UNAUTHORIZED,
            ) => ProblemVariant::BootstrapUnauthorized(
                BootstrapUnauthorizedCode::parse(code)
                    .ok_or(ProblemContractError::InvalidVariantTuple)?,
            ),
            (
                StatusCode::FORBIDDEN,
                PROBLEM_SAFE_TYPE_FORBIDDEN,
                PROBLEM_SAFE_TITLE_FORBIDDEN,
                PROBLEM_SAFE_DETAIL_FORBIDDEN,
            ) => ProblemVariant::Forbidden(
                ForbiddenCode::parse(code).ok_or(ProblemContractError::InvalidVariantTuple)?,
            ),
            (
                StatusCode::NOT_FOUND,
                PROBLEM_SAFE_TYPE_NOT_FOUND,
                PROBLEM_SAFE_TITLE_NOT_FOUND,
                PROBLEM_SAFE_DETAIL_NOT_FOUND,
            ) => ProblemVariant::NotFound(
                NotFoundCode::parse(code).ok_or(ProblemContractError::InvalidVariantTuple)?,
            ),
            (
                StatusCode::CONFLICT,
                PROBLEM_SAFE_TYPE_SUBMISSION_CONFLICT,
                PROBLEM_SAFE_TITLE_SUBMISSION_CONFLICT,
                PROBLEM_SAFE_DETAIL_SUBMISSION_CONFLICT,
            ) => ProblemVariant::SubmissionConflict(
                SubmissionConflictCode::parse(code)
                    .ok_or(ProblemContractError::InvalidVariantTuple)?,
            ),
            (
                StatusCode::CONFLICT,
                PROBLEM_SAFE_TYPE_STALE_REVISION_CONFLICT,
                PROBLEM_SAFE_TITLE_STALE_REVISION_CONFLICT,
                PROBLEM_SAFE_DETAIL_STALE_REVISION_CONFLICT,
            ) if code == "stale_revision" => ProblemVariant::StaleRevisionConflict,
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                PROBLEM_SAFE_TYPE_INTERNAL,
                PROBLEM_SAFE_TITLE_INTERNAL,
                PROBLEM_SAFE_DETAIL_INTERNAL,
            ) if code == "internal_error" => ProblemVariant::Internal,
            (
                StatusCode::SERVICE_UNAVAILABLE,
                PROBLEM_SAFE_TYPE_UNAVAILABLE,
                PROBLEM_SAFE_TITLE_UNAVAILABLE,
                PROBLEM_SAFE_DETAIL_UNAVAILABLE,
            ) if code == "store_unavailable" => ProblemVariant::Unavailable,
            _ => return Err(ProblemContractError::InvalidVariantTuple),
        };
        if !is_valid_problem_instance(instance) {
            return Err(ProblemContractError::InvalidInstance);
        }
        Ok(Self {
            variant,
            instance: instance.to_owned(),
        })
    }

    /// Strictly parses and validates a serialized RFC 9457 JSON object against the
    /// expected HTTP status and all closed OpenAPI v1 Problem variants.
    pub fn parse_wire_value(
        value: &serde_json::Value,
        http_status: StatusCode,
    ) -> Result<Self, ProblemContractError> {
        let object = value
            .as_object()
            .ok_or(ProblemContractError::InvalidFieldType)?;

        let problem_type = required_str(object, "type")?;
        let title = required_str(object, "title")?;
        let status_u64 = required_u64(object, "status")?;
        let detail = required_str(object, "detail")?;
        let code = required_str(object, "code")?;
        let instance = required_str(object, "instance")?;

        if status_u64 != u64::from(http_status.as_u16()) {
            return Err(ProblemContractError::StatusMismatch);
        }

        let is_validation =
            http_status == StatusCode::BAD_REQUEST && problem_type == PROBLEM_SAFE_TYPE_VALIDATION;

        if is_validation {
            for key in object.keys() {
                if !matches!(
                    key.as_str(),
                    "type" | "title" | "status" | "detail" | "code" | "instance" | "errors"
                ) {
                    return Err(ProblemContractError::UnexpectedExtraField);
                }
            }
            if title != PROBLEM_SAFE_TITLE_VALIDATION
                || detail != PROBLEM_SAFE_DETAIL_VALIDATION
                || code != "validation_error"
            {
                return Err(ProblemContractError::InvalidVariantTuple);
            }
            let raw_errors = match object.get("errors") {
                None => return Err(ProblemContractError::MissingRequiredField),
                Some(raw) => raw
                    .as_array()
                    .ok_or(ProblemContractError::InvalidFieldType)?,
            };
            let mut parsed_errors = Vec::with_capacity(raw_errors.len());
            for item in raw_errors {
                let item_obj = item
                    .as_object()
                    .ok_or(ProblemContractError::InvalidFieldType)?;
                for key in item_obj.keys() {
                    if !matches!(key.as_str(), "field" | "code" | "message") {
                        return Err(ProblemContractError::UnexpectedExtraField);
                    }
                }
                let field = required_str(item_obj, "field")?;
                let field_code = required_str(item_obj, "code")?;
                let message = required_str(item_obj, "message")?;
                parsed_errors.push(ProblemFieldError::new(field, field_code, message)?);
            }
            return Self::try_validation(instance, parsed_errors);
        }

        for key in object.keys() {
            if key == "errors" {
                return Err(ProblemContractError::UnexpectedErrorsField);
            }
            if !matches!(
                key.as_str(),
                "type" | "title" | "status" | "detail" | "code" | "instance"
            ) {
                return Err(ProblemContractError::UnexpectedExtraField);
            }
        }

        Self::from_non_validation_parts(http_status, problem_type, title, detail, code, instance)
    }

    pub const fn variant(&self) -> &ProblemVariant {
        &self.variant
    }

    pub const fn problem_type(&self) -> &'static str {
        match &self.variant {
            ProblemVariant::Validation { .. } => PROBLEM_SAFE_TYPE_VALIDATION,
            ProblemVariant::Unauthorized => PROBLEM_SAFE_TYPE_UNAUTHORIZED,
            ProblemVariant::BootstrapUnauthorized(_) => PROBLEM_SAFE_TYPE_BOOTSTRAP_UNAUTHORIZED,
            ProblemVariant::Forbidden(_) => PROBLEM_SAFE_TYPE_FORBIDDEN,
            ProblemVariant::NotFound(_) => PROBLEM_SAFE_TYPE_NOT_FOUND,
            ProblemVariant::SubmissionConflict(_) => PROBLEM_SAFE_TYPE_SUBMISSION_CONFLICT,
            ProblemVariant::StaleRevisionConflict => PROBLEM_SAFE_TYPE_STALE_REVISION_CONFLICT,
            ProblemVariant::Internal => PROBLEM_SAFE_TYPE_INTERNAL,
            ProblemVariant::Unavailable => PROBLEM_SAFE_TYPE_UNAVAILABLE,
        }
    }

    pub const fn title(&self) -> &'static str {
        match &self.variant {
            ProblemVariant::Validation { .. } => PROBLEM_SAFE_TITLE_VALIDATION,
            ProblemVariant::Unauthorized => PROBLEM_SAFE_TITLE_UNAUTHORIZED,
            ProblemVariant::BootstrapUnauthorized(_) => PROBLEM_SAFE_TITLE_BOOTSTRAP_UNAUTHORIZED,
            ProblemVariant::Forbidden(_) => PROBLEM_SAFE_TITLE_FORBIDDEN,
            ProblemVariant::NotFound(_) => PROBLEM_SAFE_TITLE_NOT_FOUND,
            ProblemVariant::SubmissionConflict(_) => PROBLEM_SAFE_TITLE_SUBMISSION_CONFLICT,
            ProblemVariant::StaleRevisionConflict => PROBLEM_SAFE_TITLE_STALE_REVISION_CONFLICT,
            ProblemVariant::Internal => PROBLEM_SAFE_TITLE_INTERNAL,
            ProblemVariant::Unavailable => PROBLEM_SAFE_TITLE_UNAVAILABLE,
        }
    }

    pub const fn status(&self) -> StatusCode {
        match &self.variant {
            ProblemVariant::Validation { .. } => StatusCode::BAD_REQUEST,
            ProblemVariant::Unauthorized | ProblemVariant::BootstrapUnauthorized(_) => {
                StatusCode::UNAUTHORIZED
            }
            ProblemVariant::Forbidden(_) => StatusCode::FORBIDDEN,
            ProblemVariant::NotFound(_) => StatusCode::NOT_FOUND,
            ProblemVariant::SubmissionConflict(_) | ProblemVariant::StaleRevisionConflict => {
                StatusCode::CONFLICT
            }
            ProblemVariant::Internal => StatusCode::INTERNAL_SERVER_ERROR,
            ProblemVariant::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        }
    }

    pub const fn status_code(&self) -> u16 {
        self.status().as_u16()
    }

    pub const fn detail(&self) -> &'static str {
        match &self.variant {
            ProblemVariant::Validation { .. } => PROBLEM_SAFE_DETAIL_VALIDATION,
            ProblemVariant::Unauthorized => PROBLEM_SAFE_DETAIL_UNAUTHORIZED,
            ProblemVariant::BootstrapUnauthorized(_) => PROBLEM_SAFE_DETAIL_BOOTSTRAP_UNAUTHORIZED,
            ProblemVariant::Forbidden(_) => PROBLEM_SAFE_DETAIL_FORBIDDEN,
            ProblemVariant::NotFound(_) => PROBLEM_SAFE_DETAIL_NOT_FOUND,
            ProblemVariant::SubmissionConflict(_) => PROBLEM_SAFE_DETAIL_SUBMISSION_CONFLICT,
            ProblemVariant::StaleRevisionConflict => PROBLEM_SAFE_DETAIL_STALE_REVISION_CONFLICT,
            ProblemVariant::Internal => PROBLEM_SAFE_DETAIL_INTERNAL,
            ProblemVariant::Unavailable => PROBLEM_SAFE_DETAIL_UNAVAILABLE,
        }
    }

    pub const fn code(&self) -> &'static str {
        match &self.variant {
            ProblemVariant::Validation { .. } => "validation_error",
            ProblemVariant::Unauthorized => "unauthorized",
            ProblemVariant::BootstrapUnauthorized(code) => code.as_str(),
            ProblemVariant::Forbidden(code) => code.as_str(),
            ProblemVariant::NotFound(code) => code.as_str(),
            ProblemVariant::SubmissionConflict(code) => code.as_str(),
            ProblemVariant::StaleRevisionConflict => "stale_revision",
            ProblemVariant::Internal => "internal_error",
            ProblemVariant::Unavailable => "store_unavailable",
        }
    }

    pub fn instance(&self) -> &str {
        &self.instance
    }

    pub fn errors(&self) -> Option<&[ProblemFieldError]> {
        match &self.variant {
            ProblemVariant::Validation { errors } => Some(errors.as_slice()),
            _ => None,
        }
    }
}

#[derive(Serialize)]
struct ProblemWire<'a> {
    r#type: &'static str,
    title: &'static str,
    status: u16,
    detail: &'static str,
    code: &'static str,
    instance: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    errors: Option<&'a [ProblemFieldError]>,
}

impl Serialize for ProblemDetails {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let wire = ProblemWire {
            r#type: self.problem_type(),
            title: self.title(),
            status: self.status_code(),
            detail: self.detail(),
            code: self.code(),
            instance: self.instance(),
            errors: self.errors(),
        };
        wire.serialize(serializer)
    }
}

impl IntoResponse for ProblemDetails {
    fn into_response(self) -> Response {
        let (status, body) = match serde_json::to_vec(&self) {
            Ok(bytes) => (self.status(), bytes),
            Err(_) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                FALLBACK_INTERNAL_JSON.as_bytes().to_vec(),
            ),
        };
        let mut response = (status, body).into_response();
        response
            .headers_mut()
            .insert(CONTENT_TYPE, HeaderValue::from_static(PROBLEM_MEDIA_TYPE));
        response.headers_mut().insert(
            CACHE_CONTROL,
            HeaderValue::from_static(CACHE_CONTROL_NO_STORE),
        );
        response
            .headers_mut()
            .insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
        response
    }
}

/// Validates `ProblemFieldError.field` against `^[$A-Za-z_][A-Za-z0-9_.\[\]-]*$` (`1..=120`).
pub fn is_valid_field_name(value: &str) -> bool {
    if value.is_empty() || value.len() > MAX_PROBLEM_FIELD_BYTES {
        return false;
    }
    let bytes = value.as_bytes();
    let first_ok = bytes[0] == b'$' || bytes[0].is_ascii_alphabetic() || bytes[0] == b'_';
    first_ok
        && bytes[1..].iter().all(|&byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'[' | b']' | b'-')
        })
}

/// Validates `Problem.code` / `ProblemFieldError.code` against `^[a-z][a-z0-9_.]*$`.
pub fn is_valid_problem_code(value: &str) -> bool {
    let bytes = value.as_bytes();
    let Some(&first) = bytes.first() else {
        return false;
    };
    first.is_ascii_lowercase()
        && bytes[1..].iter().all(|&byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'.')
        })
}

/// Validates `Problem.instance` against `^/[A-Za-z0-9_./-]*$`, `maxLength: 240`,
/// and rejects path-traversal segments (`..`).
pub fn is_valid_problem_instance(value: &str) -> bool {
    value.starts_with('/')
        && value.len() <= MAX_PROBLEM_INSTANCE_BYTES
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'_' | b'.' | b'-'))
        && !value.split('/').any(|segment| segment == "..")
}

/// Returns `candidate` when it satisfies `is_valid_problem_instance`, otherwise `/unknown`.
pub fn sanitize_problem_instance(candidate: &str) -> String {
    if is_valid_problem_instance(candidate) {
        candidate.to_owned()
    } else {
        PROBLEM_FALLBACK_INSTANCE.to_owned()
    }
}

/// Maps a known static route path to its allowlisted problem `instance` identifier,
/// returning `/unknown` for any unrecognized path so untrusted paths are never reflected.
pub const fn safe_known_instance(path: &str) -> &'static str {
    match path.as_bytes() {
        b"/" => "/",
        b"/api/v1/health" => "/api/v1/health",
        b"/api/v1/diagnostics" => "/api/v1/diagnostics",
        b"/api/v1/mode" => "/api/v1/mode",
        b"/api/v1/session/bootstrap" => "/api/v1/session/bootstrap",
        b"/api/v1/session" => "/api/v1/session",
        b"/api/v1/session/login" => "/api/v1/session/login",
        b"/api/v1/session/options" => "/api/v1/session/options",
        b"/api/v1/session/passkey/start" => "/api/v1/session/passkey/start",
        b"/api/v1/session/passkey/finish" => "/api/v1/session/passkey/finish",
        b"/api/v1/session/recovery/request" => "/api/v1/session/recovery/request",
        b"/api/v1/session/recovery/complete" => "/api/v1/session/recovery/complete",
        b"/api/v1/session/security" => "/api/v1/session/security",
        b"/api/v1/session/passkeys/register" => "/api/v1/session/passkeys/register",
        b"/api/v1/session/passkeys/confirm" => "/api/v1/session/passkeys/confirm",
        b"/api/v1/session/passkeys/remove" => "/api/v1/session/passkeys/remove",
        b"/api/v1/session/elevation/start" => "/api/v1/session/elevation/start",
        b"/api/v1/session/email/start" => "/api/v1/session/email/start",
        b"/api/v1/session/elevation/confirm" => "/api/v1/session/elevation/confirm",
        b"/api/v1/session/email/confirm" => "/api/v1/session/email/confirm",
        b"/api/v1/session/email/remove" => "/api/v1/session/email/remove",
        b"/api/v1/access-requests" => "/api/v1/access-requests",
        b"/api/v1/accounts/test-bed" => "/api/v1/accounts/test-bed",
        b"/api/v1/accounts/requests" => "/api/v1/accounts/requests",
        b"/api/v1/accounts/requests/approve" => "/api/v1/accounts/requests/approve",
        b"/api/v1/accounts/requests/decline" => "/api/v1/accounts/requests/decline",
        b"/api/v1/accounts/mail" => "/api/v1/accounts/mail",
        b"/api/v1/accounts/invite" => "/api/v1/accounts/invite",
        b"/api/v1/accounts/resend" => "/api/v1/accounts/resend",
        b"/api/v1/invitations/email" => "/api/v1/invitations/email",
        b"/api/v1/session/logout" => "/api/v1/session/logout",
        b"/api/v1/session/password" => "/api/v1/session/password",
        b"/api/v1/accounts" => "/api/v1/accounts",
        b"/api/v1/invitations" => "/api/v1/invitations",
        b"/api/v1/market/history" => "/api/v1/market/history",
        b"/api/v1/market/ticker" => "/api/v1/market/ticker",
        b"/api/v1/room-list/events" => "/api/v1/room-list/events",
        b"/api/v1/rooms" => "/api/v1/rooms",
        b"/api/v1/preferences" => "/api/v1/preferences",
        _ => PROBLEM_FALLBACK_INSTANCE,
    }
}

/// Enforces the OpenAPI `Problem.title`, `Problem.detail` and `ProblemFieldError.message`
/// safe-text invariants using plain Rust case-insensitive checks without `(?!...)` regexes.
pub fn is_safe_problem_text(value: &str, max_chars: usize) -> bool {
    let char_count = value.chars().count();
    if char_count == 0 || char_count > max_chars {
        return false;
    }
    if value
        .chars()
        .any(|ch| ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}'))
    {
        return false;
    }

    let lowered = value.to_ascii_lowercase();
    if FORBIDDEN_TEXT_SUBSTRINGS
        .iter()
        .any(|needle| lowered.contains(needle))
    {
        return false;
    }
    if FORBIDDEN_TEXT_PHRASES
        .iter()
        .any(|&(first, second)| contains_whitespace_separated_phrase(&lowered, first, second))
    {
        return false;
    }

    true
}

fn required_str<'a>(
    object: &'a serde_json::Map<String, serde_json::Value>,
    key: &str,
) -> Result<&'a str, ProblemContractError> {
    match object.get(key) {
        None => Err(ProblemContractError::MissingRequiredField),
        Some(value) => value.as_str().ok_or(ProblemContractError::InvalidFieldType),
    }
}

fn required_u64(
    object: &serde_json::Map<String, serde_json::Value>,
    key: &str,
) -> Result<u64, ProblemContractError> {
    match object.get(key) {
        None => Err(ProblemContractError::MissingRequiredField),
        Some(value) => value.as_u64().ok_or(ProblemContractError::InvalidFieldType),
    }
}

fn contains_whitespace_separated_phrase(haystack_lower: &str, first: &str, second: &str) -> bool {
    let mut offset = 0;
    while let Some(pos) = haystack_lower[offset..].find(first) {
        let after_first = offset + pos + first.len();
        let rest = &haystack_lower[after_first..];
        let ws_len: usize = rest
            .chars()
            .take_while(|ch| ch.is_whitespace())
            .map(char::len_utf8)
            .sum();
        if ws_len > 0 && rest[ws_len..].starts_with(second) {
            return true;
        }
        offset = after_first;
    }
    false
}
