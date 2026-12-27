//! Authenticated `/api/v1` personal tool-execution approval and redacted runtime
//! audit endpoints (`terminalq-03-runtime:T313`).
//!
//! Mounts strictly additive routes under `/api/v1`:
//! - `GET /api/v1/me/approvals`
//! - `POST /api/v1/me/approvals/{approval_id}/decision`
//! - `GET /api/v1/audit/events`
//!
//! Enforces `cookieAuth`, loopback `Host`/`Origin`, spoof-header rejection,
//! `Cache-Control: no-store`, `X-Content-Type-Options: nosniff`, strict
//! duplicate-key JSON rejection (`400`, never `422`), bot approval denial
//! (`403`), concurrent exhausted-allowance `409 RuntimeConflictProblem`, and
//! redacted audit responses that never expose private reasoning, prompt bodies,
//! raw process streams or credentials.

#![forbid(unsafe_code)]

use crate::auth::AuthState;
use crate::errors::{
    ForbiddenCode, NotFoundCode, ProblemDetails, ProblemFieldError, sanitize_problem_instance,
};
use crate::policy_guard::{
    AllowedOrigin, apply_no_store_headers, validate_request_host_and_origin,
};
use crate::routes;
use crate::runtime_routes::{
    authenticate_runtime_caller, forbidden_response, internal_with_headers, is_contract_identifier,
    json_no_store, not_found_response, parse_contract_bot_id, parse_contract_run_id,
    parse_idempotency_key, parse_limit_param, parse_query_params, parse_strict_json_body,
    runtime_conflict_response, runtime_validation_errors_response, unavailable_response,
    validate_cursor_chars, validation_errors_response, validation_response,
};
use axum::Router;
use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, PathRejection};
use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use std::sync::Arc;
use std::time::Duration;
use terminalq_domain::approval::{
    ApprovalDecisionKind, ApprovalId, ApprovalStatus, CanonicalArgsDigest,
};
use terminalq_domain::bot::ToolId;
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::Revision;
use terminalq_domain::room::RoomId;
use terminalq_runtime::approval_resume::{
    ApprovalAutoResumer, ApprovalContinuationExecutor, ApprovalEventSink, ApprovalResumeDispatch,
    ApprovalResumeError,
};
use terminalq_store::approvals::{
    ApprovalDecisionWire, ApprovalRecord, ApprovalStore, ApprovalStoreError, DecideApprovalCommand,
    ListPersonalApprovalsQuery,
};
use terminalq_store::events::{DurableEvent, EventStore};
use terminalq_store::runtime_audit::{
    AuditViewerScope, RuntimeAuditActionKind, RuntimeAuditListRecord, RuntimeAuditQuery,
    RuntimeAuditStore, RuntimeAuditStoreError, WITHHELD_AFTER_REVOCATION_SUMMARY,
    contains_forbidden_runtime_content, sanitize_audit_summary,
};

const ME_APPROVALS_PATH: &str = "/api/v1/me/approvals";
const ME_APPROVAL_DECISION_PATH: &str = "/api/v1/me/approvals/{approval_id}/decision";
const AUDIT_EVENTS_PATH: &str = "/api/v1/audit/events";
const FALLBACK_APPROVAL_DECISION_INSTANCE: &str = "/api/v1/me/approvals/_/decision";

struct SseApprovalEventSink {
    sse: crate::sse::SseService,
}

impl ApprovalEventSink for SseApprovalEventSink {
    fn publish_committed(&self, events: Vec<DurableEvent>) {
        for event in events {
            let _ = self.sse.publish_committed(event);
        }
    }

    fn on_publish_error(&self, room_id: &RoomId) {
        let _ = self.sse.authorization_changed_room(room_id);
    }
}

/// Wire response matching `components.schemas.ApprovalDecisionResult`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ApprovalDecisionResponse {
    pub approval: ApprovalRecord,
    pub idempotent_replay: bool,
    pub resumed_turn_id: Option<String>,
    pub resumed_run_id: Option<String>,
    pub published_contribution_id: Option<String>,
}

/// Shared state for `/api/v1/me/approvals*` and `/api/v1/audit/events`.
#[derive(Clone)]
pub struct RuntimeApprovalRoutesState {
    auth: AuthState,
    pool: Option<SqlitePool>,
    clock: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>,
    auto_resumer: Option<ApprovalAutoResumer>,
    sse_sink: Option<crate::sse::SseService>,
}

impl RuntimeApprovalRoutesState {
    pub fn new(auth: AuthState, pool: Option<SqlitePool>) -> Self {
        let clock: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync> =
            Arc::new(|| DateTime::<Utc>::from(std::time::SystemTime::now()));
        let auto_resumer = pool.as_ref().map(|p| {
            ApprovalAutoResumer::new(ApprovalStore::new(p.clone()), EventStore::new(p.clone()))
                .with_clock(Arc::clone(&clock))
        });
        Self {
            auth,
            pool,
            clock,
            auto_resumer,
            sse_sink: None,
        }
    }

    pub fn with_clock(mut self, clock: impl Fn() -> DateTime<Utc> + Send + Sync + 'static) -> Self {
        let clock: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync> = Arc::new(clock);
        self.clock = Arc::clone(&clock);
        if let Some(resumer) = self.auto_resumer.take() {
            self.auto_resumer = Some(resumer.with_clock(clock));
        }
        self
    }

    /// Replaces the [`ApprovalAutoResumer`] used for `APPROVE ONCE` auto-resume,
    /// forwarding the route state's configured clock (`F-009`) and SSE sink.
    pub fn with_auto_resumer(mut self, mut resumer: ApprovalAutoResumer) -> Self {
        resumer = resumer.with_clock(Arc::clone(&self.clock));
        if let Some(ref sse) = self.sse_sink {
            resumer = resumer.with_event_sink(Arc::new(SseApprovalEventSink { sse: sse.clone() }));
        }
        self.auto_resumer = Some(resumer);
        self
    }

    /// Overrides the bounded inline wait duration for `APPROVE ONCE` auto-resume
    /// (defaults to `1500ms` per `D001`).
    pub fn with_inline_resume_wait(mut self, wait: Duration) -> Self {
        if let Some(resumer) = self.auto_resumer.take() {
            self.auto_resumer = Some(resumer.with_inline_wait(wait));
        }
        self
    }

    /// Installs a custom continuation executor for `APPROVE ONCE` auto-resume.
    pub fn with_continuation_executor(
        mut self,
        executor: Arc<dyn ApprovalContinuationExecutor>,
    ) -> Self {
        if let Some(resumer) = self.auto_resumer.take() {
            self.auto_resumer = Some(resumer.with_executor(executor));
        }
        self
    }

    /// Bridges committed `approval.resolved`, `toolcall.status`, and
    /// `contribution.created` events into a live [`crate::sse::SseService`].
    pub fn with_sse_sink(mut self, sse_sink: crate::sse::SseService) -> Self {
        if let Some(resumer) = self.auto_resumer.take() {
            self.auto_resumer = Some(resumer.with_event_sink(Arc::new(SseApprovalEventSink {
                sse: sse_sink.clone(),
            })));
        }
        self.sse_sink = Some(sse_sink);
        self
    }

    fn now_utc_string(&self) -> String {
        (self.clock)().to_rfc3339_opts(SecondsFormat::Secs, true)
    }
}

/// Builds the authenticated, loopback-guarded `/api/v1` router for personal
/// invocation-bound tool-execution approvals and redacted runtime audit events.
pub fn router(state: RuntimeApprovalRoutesState) -> Router {
    Router::new()
        .route(ME_APPROVALS_PATH, get(list_me_approvals))
        .route(ME_APPROVAL_DECISION_PATH, post(decide_me_approval))
        .route(AUDIT_EVENTS_PATH, get(list_audit_events))
        .layer(middleware::from_fn(enforce_approval_request_safety))
        .with_state(state)
}

async fn enforce_approval_request_safety(request: Request, next: Next) -> Response {
    let instance = safe_approval_instance(request.uri().path());
    let allowed_origin = request.extensions().get::<AllowedOrigin>();
    if let Err(code) =
        validate_request_host_and_origin(request.headers(), request.method(), allowed_origin)
    {
        let mut response = ProblemDetails::forbidden(code, &instance).into_response();
        apply_no_store_headers(&mut response);
        return response;
    }
    let mut response = next.run(request).await;
    apply_no_store_headers(&mut response);
    response
}

fn safe_approval_instance(path: &str) -> String {
    if matches!(path, ME_APPROVALS_PATH | AUDIT_EVENTS_PATH) {
        return path.to_owned();
    }
    if let Some(rest) = path.strip_prefix("/api/v1/me/approvals/") {
        let parts: Vec<&str> = rest.split('/').collect();
        if parts.len() == 2 && parts[1] == "decision" && is_contract_identifier(parts[0]) {
            return sanitize_problem_instance(path);
        }
        return FALLBACK_APPROVAL_DECISION_INSTANCE.to_owned();
    }
    ME_APPROVALS_PATH.to_owned()
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ApprovalDecisionWireRequest {
    decision: String,
    expected_policy_revision: u64,
    expected_canonical_args_digest: String,
    #[serde(default)]
    note: Option<String>,
    idempotency_key: String,
}

// ============================================================================
// GET /api/v1/me/approvals
// ============================================================================

async fn list_me_approvals(
    State(state): State<RuntimeApprovalRoutesState>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let caller = match authenticate_runtime_caller(&state.auth, &headers, ME_APPROVALS_PATH) {
        Ok(caller) => caller,
        Err(response) => return response,
    };
    if caller.is_bot {
        return forbidden_response(ForbiddenCode::Forbidden, ME_APPROVALS_PATH);
    }

    let params = match parse_query_params(
        uri.query(),
        &["status", "room_id", "limit", "cursor"],
        ME_APPROVALS_PATH,
    ) {
        Ok(params) => params,
        Err(response) => return response,
    };

    let status = match params.get("status").map(String::as_str) {
        Some(raw) => match parse_approval_status(raw) {
            Some(status) => Some(status),
            None => {
                return validation_response(
                    ME_APPROVALS_PATH,
                    "status",
                    "invalid_enum",
                    "Approval status is invalid.",
                );
            }
        },
        None => None,
    };
    let room_id = match params.get("room_id").map(String::as_str) {
        Some(raw) => match routes::parse_contract_room_id(raw) {
            Ok(room_id) => Some(room_id),
            Err(()) => {
                return validation_response(
                    ME_APPROVALS_PATH,
                    "room_id",
                    "invalid_identifier",
                    "Room identifier is invalid.",
                );
            }
        },
        None => None,
    };
    let limit = match parse_limit_param(params.get("limit").map(String::as_str), ME_APPROVALS_PATH)
    {
        Ok(limit) => Some(limit),
        Err(response) => return response,
    };
    let cursor = match params.get("cursor").map(String::as_str) {
        Some(raw) => {
            if let Err(resp) = validate_cursor_chars(raw, ME_APPROVALS_PATH) {
                return resp;
            }
            Some(raw.to_owned())
        }
        None => None,
    };

    let Some(pool) = state.pool.as_ref() else {
        return unavailable_response(ME_APPROVALS_PATH);
    };

    let store = ApprovalStore::new(pool.clone());
    match store
        .list_personal_approvals(ListPersonalApprovalsQuery {
            principal_id: caller.principal_id,
            status,
            room_id,
            limit,
            cursor,
        })
        .await
    {
        Ok(list) => json_no_store(StatusCode::OK, list),
        Err(ApprovalStoreError::NotFound(_)) => {
            // GET /api/v1/me/approvals does not define 404; missing principal fails closed.
            forbidden_response(ForbiddenCode::Forbidden, ME_APPROVALS_PATH)
        }
        Err(err) => approval_store_error_response(ME_APPROVALS_PATH, err),
    }
}

// ============================================================================
// POST /api/v1/me/approvals/{approval_id}/decision
// ============================================================================

async fn decide_me_approval(
    State(state): State<RuntimeApprovalRoutesState>,
    uri: Uri,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let caller = match authenticate_runtime_caller(
        &state.auth,
        &headers,
        FALLBACK_APPROVAL_DECISION_INSTANCE,
    ) {
        Ok(caller) => caller,
        Err(response) => return response,
    };
    let (approval_id, instance) = match parse_approval_decision_path(path) {
        Ok(pair) => pair,
        Err(response) => {
            if caller.is_bot {
                return forbidden_response(
                    ForbiddenCode::Forbidden,
                    FALLBACK_APPROVAL_DECISION_INSTANCE,
                );
            }
            return response;
        }
    };

    if caller.is_bot {
        // Attempt to record a durable fail-closed `approval_rejected` audit entry
        // through `ApprovalStore::decide_approval` when a store and valid JSON body
        // are present, while unconditionally returning HTTP 403 ForbiddenProblem.
        if let (Some(pool), Ok(req)) = (
            state.pool.as_ref(),
            parse_strict_json_body::<ApprovalDecisionWireRequest>(&headers, body, &instance),
        ) {
            if let (Some(decision), Ok(digest), Ok(policy_rev)) = (
                parse_approval_decision(&req.decision),
                CanonicalArgsDigest::parse(&req.expected_canonical_args_digest),
                Revision::new(req.expected_policy_revision),
            ) {
                let store = ApprovalStore::new(pool.clone());
                let _ = store
                    .decide_approval(DecideApprovalCommand {
                        approval_id,
                        authorizer_principal_id: caller.principal_id,
                        decision,
                        expected_policy_revision: policy_rev,
                        expected_canonical_args_digest: digest,
                        note: req.note,
                        idempotency_key: terminalq_domain::ids::IdempotencyKey::parse(
                            &req.idempotency_key,
                        )
                        .ok(),
                        decided_at: state.now_utc_string(),
                    })
                    .await;
            }
        }
        return forbidden_response(ForbiddenCode::Forbidden, &instance);
    }

    if uri.query().is_some() {
        return validation_response(
            &instance,
            "$query",
            "not_allowed",
            "Query parameters are not allowed for this operation.",
        );
    }

    let req: ApprovalDecisionWireRequest = match parse_strict_json_body(&headers, body, &instance) {
        Ok(req) => req,
        Err(response) => return response,
    };

    let mut errors = Vec::new();
    let decision = match parse_approval_decision(&req.decision) {
        Some(decision) => Some(decision),
        None => {
            errors.push(ProblemFieldError::sanitized(
                "decision",
                "invalid_enum",
                "Decision must be approve or deny.",
            ));
            None
        }
    };
    let expected_policy_revision = match Revision::new(req.expected_policy_revision) {
        Ok(rev) => Some(rev),
        Err(_) => {
            errors.push(ProblemFieldError::sanitized(
                "expected_policy_revision",
                "out_of_range",
                "Expected policy revision is outside supported bounds.",
            ));
            None
        }
    };
    let expected_digest = match CanonicalArgsDigest::parse(&req.expected_canonical_args_digest) {
        Ok(digest) => Some(digest),
        Err(_) => {
            errors.push(ProblemFieldError::sanitized(
                "expected_canonical_args_digest",
                "invalid_digest",
                "Expected canonical arguments digest must be a 64-character lowercase SHA-256 hex string.",
            ));
            None
        }
    };
    let idempotency_key = parse_idempotency_key(&req.idempotency_key, &mut errors);
    if !errors.is_empty() {
        return validation_errors_response(&instance, errors);
    }

    let Some(pool) = state.pool.as_ref() else {
        return unavailable_response(&instance);
    };

    let store = ApprovalStore::new(pool.clone());
    let validated_decision = decision.expect("validated");
    let outcome = match store
        .decide_approval(DecideApprovalCommand {
            approval_id,
            authorizer_principal_id: caller.principal_id.clone(),
            decision: validated_decision,
            expected_policy_revision: expected_policy_revision.expect("validated"),
            expected_canonical_args_digest: expected_digest.expect("validated"),
            note: req.note,
            idempotency_key,
            decided_at: state.now_utc_string(),
        })
        .await
    {
        Ok(outcome) => outcome,
        Err(err) => return approval_store_error_response(&instance, err),
    };

    if outcome.idempotent_replay {
        let was_approved = outcome
            .approval
            .decision
            .as_ref()
            .map(|d| d.decision == ApprovalDecisionWire::Approve)
            .unwrap_or(false);
        let published_contribution_id = if was_approved {
            match RoomId::parse(&outcome.approval.room_id) {
                Ok(rid) => store
                    .find_published_followup_contribution(&rid, &outcome.approval.approval_id)
                    .await
                    .ok()
                    .flatten(),
                Err(_) => None,
            }
        } else {
            None
        };

        // If a prior inline continuation failed and left the approval unconsumed
        // (`status == "approved"`, `uses_consumed == 0`) with no published
        // contribution, allow an idempotent retry to recover cleanly (`F-002`).
        if was_approved
            && published_contribution_id.is_none()
            && outcome.approval.status == "approved"
            && outcome.approval.uses_consumed == 0
        {
            if let Some(ref resumer) = state.auto_resumer {
                match resumer
                    .trigger_approval_resume(&outcome.approval, &caller.principal_id)
                    .await
                {
                    Ok(ApprovalResumeDispatch::CompletedInline(done)) => {
                        return json_no_store(
                            StatusCode::OK,
                            ApprovalDecisionResponse {
                                approval: done.approval,
                                idempotent_replay: true,
                                resumed_turn_id: Some(done.resumed_turn_id),
                                resumed_run_id: Some(done.resumed_run_id),
                                published_contribution_id: Some(done.published_contribution_id),
                            },
                        );
                    }
                    Ok(ApprovalResumeDispatch::InProgress {
                        resumed_turn_id,
                        resumed_run_id,
                    }) => {
                        return json_no_store(
                            StatusCode::OK,
                            ApprovalDecisionResponse {
                                approval: outcome.approval,
                                idempotent_replay: true,
                                resumed_turn_id: Some(resumed_turn_id),
                                resumed_run_id: Some(resumed_run_id),
                                published_contribution_id: None,
                            },
                        );
                    }
                    Ok(ApprovalResumeDispatch::NotApplicable) => {}
                    Err(ApprovalResumeError::ApprovalStore(err)) => {
                        return approval_store_error_response(&instance, err);
                    }
                    Err(_) => {
                        return internal_with_headers(&instance);
                    }
                }
            }
        }

        let (resumed_turn_id, resumed_run_id) =
            if published_contribution_id.is_some() || outcome.approval.status == "consumed" {
                (
                    Some(outcome.approval.turn_id.clone()),
                    Some(outcome.approval.run_id.clone()),
                )
            } else {
                (None, None)
            };
        return json_no_store(
            StatusCode::OK,
            ApprovalDecisionResponse {
                approval: outcome.approval,
                idempotent_replay: true,
                resumed_turn_id,
                resumed_run_id,
                published_contribution_id,
            },
        );
    }

    // Deliver the initial committed `approval.resolved` (and any `toolcall.status`)
    // durable events strictly AFTER `decide_approval` committed; if reading the
    // committed range fails, force room SSE resync rather than silently creating
    // a sequence gap (`F-008`).
    if let Some(ref sse) = state.sse_sink {
        if let (Some(first_seq), Some(last_seq), Ok(room_id)) = (
            outcome.first_event_sequence,
            outcome.last_event_sequence,
            RoomId::parse(&outcome.approval.room_id),
        ) {
            let event_store = EventStore::new(pool.clone());
            match event_store
                .committed_range(&room_id, first_seq, last_seq)
                .await
            {
                Ok(events) => {
                    for event in events {
                        let _ = sse.publish_committed(event);
                    }
                }
                Err(_) => {
                    let _ = sse.authorization_changed_room(&room_id);
                }
            }
        }
    }

    if validated_decision == ApprovalDecisionKind::Approve {
        if let Some(ref resumer) = state.auto_resumer {
            match resumer
                .trigger_approval_resume(&outcome.approval, &caller.principal_id)
                .await
            {
                Ok(ApprovalResumeDispatch::CompletedInline(done)) => {
                    return json_no_store(
                        StatusCode::OK,
                        ApprovalDecisionResponse {
                            approval: done.approval,
                            idempotent_replay: false,
                            resumed_turn_id: Some(done.resumed_turn_id),
                            resumed_run_id: Some(done.resumed_run_id),
                            published_contribution_id: Some(done.published_contribution_id),
                        },
                    );
                }
                Ok(ApprovalResumeDispatch::InProgress {
                    resumed_turn_id,
                    resumed_run_id,
                }) => {
                    return json_no_store(
                        StatusCode::OK,
                        ApprovalDecisionResponse {
                            approval: outcome.approval,
                            idempotent_replay: false,
                            resumed_turn_id: Some(resumed_turn_id),
                            resumed_run_id: Some(resumed_run_id),
                            published_contribution_id: None,
                        },
                    );
                }
                Ok(ApprovalResumeDispatch::NotApplicable) => {}
                Err(ApprovalResumeError::ApprovalStore(err)) => {
                    return approval_store_error_response(&instance, err);
                }
                Err(_) => {
                    return internal_with_headers(&instance);
                }
            }
        }
    }

    json_no_store(
        StatusCode::OK,
        ApprovalDecisionResponse {
            approval: outcome.approval,
            idempotent_replay: false,
            resumed_turn_id: None,
            resumed_run_id: None,
            published_contribution_id: None,
        },
    )
}

// ============================================================================
// GET /api/v1/audit/events
// ============================================================================

async fn list_audit_events(
    State(state): State<RuntimeApprovalRoutesState>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let caller = match authenticate_runtime_caller(&state.auth, &headers, AUDIT_EVENTS_PATH) {
        Ok(caller) => caller,
        Err(response) => return response,
    };
    if caller.is_bot {
        return forbidden_response(ForbiddenCode::Forbidden, AUDIT_EVENTS_PATH);
    }

    let params = match parse_query_params(
        uri.query(),
        &[
            "room_id",
            "run_id",
            "bot_id",
            "tool_id",
            "principal_id",
            "action_kind",
            "limit",
            "cursor",
        ],
        AUDIT_EVENTS_PATH,
    ) {
        Ok(params) => params,
        Err(response) => return response,
    };

    let room_id = match params.get("room_id").map(String::as_str) {
        Some(raw) => match routes::parse_contract_room_id(raw) {
            Ok(id) => Some(id),
            Err(()) => {
                return validation_response(
                    AUDIT_EVENTS_PATH,
                    "room_id",
                    "invalid_identifier",
                    "Room identifier is invalid.",
                );
            }
        },
        None => None,
    };
    let run_id = match params.get("run_id").map(String::as_str) {
        Some(raw) => match parse_contract_run_id(raw) {
            Ok(id) => Some(id),
            Err(()) => {
                return validation_response(
                    AUDIT_EVENTS_PATH,
                    "run_id",
                    "invalid_identifier",
                    "Run identifier is invalid.",
                );
            }
        },
        None => None,
    };
    let bot_id = match params.get("bot_id").map(String::as_str) {
        Some(raw) => match parse_contract_bot_id(raw) {
            Ok(id) => Some(id),
            Err(()) => {
                return validation_response(
                    AUDIT_EVENTS_PATH,
                    "bot_id",
                    "invalid_identifier",
                    "Bot identifier is invalid.",
                );
            }
        },
        None => None,
    };
    let tool_id = match params.get("tool_id").map(String::as_str) {
        Some(raw) => match ToolId::parse(raw) {
            Ok(id) => Some(id),
            Err(_) => {
                return validation_response(
                    AUDIT_EVENTS_PATH,
                    "tool_id",
                    "invalid_identifier",
                    "Tool identifier must be a lowercase runtime slug.",
                );
            }
        },
        None => None,
    };
    let principal_id = match params.get("principal_id").map(String::as_str) {
        Some(raw) => {
            if !is_contract_identifier(raw) {
                return validation_response(
                    AUDIT_EVENTS_PATH,
                    "principal_id",
                    "invalid_identifier",
                    "Principal identifier is invalid.",
                );
            }
            match PrincipalId::parse(raw) {
                Ok(id) => Some(id),
                Err(_) => {
                    return validation_response(
                        AUDIT_EVENTS_PATH,
                        "principal_id",
                        "invalid_identifier",
                        "Principal identifier is invalid.",
                    );
                }
            }
        }
        None => None,
    };
    let action_kind = match params.get("action_kind").map(String::as_str) {
        Some(raw) => match RuntimeAuditActionKind::parse(raw) {
            Some(kind) => Some(kind),
            None => {
                return validation_response(
                    AUDIT_EVENTS_PATH,
                    "action_kind",
                    "invalid_enum",
                    "Audit action_kind is invalid.",
                );
            }
        },
        None => None,
    };
    let limit = match parse_limit_param(params.get("limit").map(String::as_str), AUDIT_EVENTS_PATH)
    {
        Ok(limit) => Some(limit),
        Err(response) => return response,
    };
    let cursor = match params.get("cursor").map(String::as_str) {
        Some(raw) => {
            if let Err(resp) = validate_cursor_chars(raw, AUDIT_EVENTS_PATH) {
                return resp;
            }
            Some(raw.to_owned())
        }
        None => None,
    };

    let Some(pool) = state.pool.as_ref() else {
        return unavailable_response(AUDIT_EVENTS_PATH);
    };

    let viewer_scope = if caller.role == "owner" {
        AuditViewerScope::Operator
    } else {
        AuditViewerScope::Principal
    };
    let has_room_filter = room_id.is_some();

    let store = RuntimeAuditStore::new(pool.clone());
    match store
        .list_events(RuntimeAuditQuery {
            viewer_principal_id: caller.principal_id,
            viewer_scope,
            room_id,
            run_id,
            bot_id,
            tool_id,
            principal_id,
            approval_id: None,
            tool_call_id: None,
            action_kind,
            limit,
            cursor,
        })
        .await
    {
        Ok(mut list) => {
            // Defense-in-depth: guarantee every returned audit summary omits
            // private reasoning, prompt bodies, raw process streams or credentials.
            for item in &mut list.items {
                item.redacted = true;
                if item.outcome_summary != WITHHELD_AFTER_REVOCATION_SUMMARY
                    && contains_forbidden_runtime_content(&item.outcome_summary)
                {
                    item.outcome_summary =
                        sanitize_audit_summary(&item.outcome_summary, &item.outcome_code);
                }
            }
            json_no_store(StatusCode::OK, list)
        }
        Err(RuntimeAuditStoreError::NotFound(msg)) => {
            // OpenAPI `GET /api/v1/audit/events` declares 200/400/401/403/500/503 (no 404).
            if viewer_scope == AuditViewerScope::Operator
                && has_room_filter
                && msg.starts_with("room ")
            {
                json_no_store(
                    StatusCode::OK,
                    RuntimeAuditListRecord {
                        items: Vec::new(),
                        next_cursor: None,
                        total: 0,
                    },
                )
            } else {
                forbidden_response(ForbiddenCode::Forbidden, AUDIT_EVENTS_PATH)
            }
        }
        Err(err) => audit_store_error_response(AUDIT_EVENTS_PATH, err),
    }
}

// ============================================================================
// Parsing & Error Mapping Helpers
// ============================================================================

#[allow(clippy::result_large_err)]
fn parse_approval_decision_path(
    path: Result<Path<String>, PathRejection>,
) -> Result<(ApprovalId, String), Response> {
    let raw = match path {
        Ok(Path(approval_id)) => approval_id,
        Err(_) => {
            return Err(validation_response(
                FALLBACK_APPROVAL_DECISION_INSTANCE,
                "approval_id",
                "invalid_identifier",
                "Approval identifier is invalid.",
            ));
        }
    };
    if !is_contract_identifier(&raw) {
        return Err(validation_response(
            FALLBACK_APPROVAL_DECISION_INSTANCE,
            "approval_id",
            "invalid_identifier",
            "Approval identifier is invalid.",
        ));
    }
    let Ok(approval_id) = ApprovalId::parse(&raw) else {
        return Err(validation_response(
            FALLBACK_APPROVAL_DECISION_INSTANCE,
            "approval_id",
            "invalid_identifier",
            "Approval identifier is invalid.",
        ));
    };
    let instance = sanitize_problem_instance(&format!("/api/v1/me/approvals/{raw}/decision"));
    Ok((approval_id, instance))
}

fn parse_approval_status(raw: &str) -> Option<ApprovalStatus> {
    match raw {
        "pending" => Some(ApprovalStatus::Pending),
        "approved" => Some(ApprovalStatus::Approved),
        "denied" => Some(ApprovalStatus::Denied),
        "cancelled" => Some(ApprovalStatus::Cancelled),
        "expired" => Some(ApprovalStatus::Expired),
        "consumed" => Some(ApprovalStatus::Consumed),
        _ => None,
    }
}

fn parse_approval_decision(raw: &str) -> Option<ApprovalDecisionKind> {
    match raw {
        "approve" => Some(ApprovalDecisionKind::Approve),
        "deny" => Some(ApprovalDecisionKind::Deny),
        _ => None,
    }
}

fn approval_store_error_response(instance: &str, err: ApprovalStoreError) -> Response {
    match err {
        ApprovalStoreError::Validation(errs) => runtime_validation_errors_response(instance, errs),
        ApprovalStoreError::Conflict { code, .. } => runtime_conflict_response(code, instance),
        ApprovalStoreError::Forbidden { .. } => {
            forbidden_response(ForbiddenCode::Forbidden, instance)
        }
        ApprovalStoreError::NotFound(_) => not_found_response(NotFoundCode::NotFound, instance),
        ApprovalStoreError::Storage(_) => unavailable_response(instance),
        ApprovalStoreError::CorruptData(_) => internal_with_headers(instance),
    }
}

fn audit_store_error_response(instance: &str, err: RuntimeAuditStoreError) -> Response {
    match err {
        RuntimeAuditStoreError::Validation(errs) => {
            runtime_validation_errors_response(instance, errs)
        }
        RuntimeAuditStoreError::Conflict { .. } | RuntimeAuditStoreError::Forbidden(_) => {
            forbidden_response(ForbiddenCode::Forbidden, instance)
        }
        RuntimeAuditStoreError::NotFound(_) => {
            forbidden_response(ForbiddenCode::Forbidden, instance)
        }
        RuntimeAuditStoreError::Storage(_) => unavailable_response(instance),
        RuntimeAuditStoreError::CorruptData(_) => internal_with_headers(instance),
    }
}
