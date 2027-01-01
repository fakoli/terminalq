//! Authenticated `/api/v1/rooms/{room_id}/{members,invitations}` and
//! `/api/v1/invitations/{invitation_id}` HTTP endpoints (`terminalq-02-rooms:T205`).
//!
//! Enforces `cookieAuth`, loopback `Host`/`Origin`, `Cache-Control: no-store`,
//! strict duplicate-key JSON rejection (HTTP `400`, never `422`), closed RFC 9457
//! `409 RoomConflictProblem` codes (`invitation_unavailable`,
//! `stale_roster_revision`, `conflicting_idempotency_key`, `room_read_only`,
//! `room_expired`), D001 launch sharing gates, bot capability disclosure checks,
//! participant removal with atomic work cancellation, and reusable role/history
//! authorization guards.

#![forbid(unsafe_code)]

use crate::auth::AuthState;
use crate::errors::{ForbiddenCode, NotFoundCode, ProblemDetails, ProblemFieldError};
use crate::policy_guard::{
    AllowedOrigin, apply_no_store_headers, extract_client_supplied_principals,
    validate_request_host_and_origin,
};
use crate::rooms_lifecycle::room_conflict_response;
use crate::routes;
use crate::submission::{ExpectedRevision, deserialize_non_null_revision};
use axum::Router;
use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, PathRejection};
use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::de::{DeserializeOwned, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use std::collections::HashSet;
use std::fmt;
use std::sync::Arc;
use terminalq_domain::identity::{PrincipalId, PrincipalKind};
use terminalq_domain::ids::IdempotencyKey;
use terminalq_domain::membership::{
    HistoryBoundaryMode, InvitationId, RoomAction, RoomInvitationStatus, RoomMembershipRole,
};
use terminalq_domain::room::RoomId;
use terminalq_store::membership::{
    AcceptInvitationCommand, AuthorizedParticipant, CreateInvitationCommand,
    MAX_INVITATION_EXPIRES_IN_HOURS, MIN_INVITATION_EXPIRES_IN_HOURS, MembershipStore,
    MembershipStoreError, RemoveMemberCommand, RevokeInvitationCommand, UpdateMemberCommand,
    is_valid_invitation_code,
};
use terminalq_store::room_lifecycle::{RoomConflictCode, is_contract_identifier};

const ROOM_MEMBERS_PATH: &str = "/api/v1/rooms/{room_id}/members";
const ROOM_MEMBER_ITEM_PATH: &str = "/api/v1/rooms/{room_id}/members/{principal_id}";
const ROOM_INVITATIONS_PATH: &str = "/api/v1/rooms/{room_id}/invitations";
const ROOM_INVITATION_REVOKE_PATH: &str =
    "/api/v1/rooms/{room_id}/invitations/{invitation_id}/revoke";
const INVITATION_ITEM_PATH: &str = "/api/v1/invitations/{invitation_id}";
const INVITATION_ACCEPT_PATH: &str = "/api/v1/invitations/{invitation_id}/accept";

const FALLBACK_MEMBERS_INSTANCE: &str = "/api/v1/rooms/_/members";
const FALLBACK_INVITATIONS_INSTANCE: &str = "/api/v1/invitations/_";
const MAX_INSTANCE_BYTES: usize = 240;
const MAX_JSON_BODY_BYTES: usize = 64 * 1024;
const MAX_REASON_CHARS: usize = 240;

const INVALID_ROSTER_REVISION_MARKER: &str =
    "expected_roster_revision must be a non-negative integer";
const INVALID_ROOM_ROLE_MARKER: &str = "room_role must be a string";
const INVALID_HISTORY_SEQ_MARKER: &str = "history_visible_from_seq must be a non-negative integer";
const INVALID_IDEMPOTENCY_KEY_MARKER: &str = "idempotency_key must be a string";
const INVALID_EXPIRES_IN_HOURS_MARKER: &str = "expires_in_hours must be an integer";
const INVALID_CONFIRM_BOT_MARKER: &str = "confirm_bot_disclosure must be a boolean";
const INVALID_INVITATION_CODE_MARKER: &str = "invitation_code must be a string";

/// Shared state for room membership and invitation handlers.
#[derive(Clone)]
pub struct RoomsMembershipState {
    auth_states: Vec<AuthState>,
    store: MembershipStore,
    clock: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>,
}

impl RoomsMembershipState {
    pub fn new(auth: AuthState, store: MembershipStore) -> Self {
        Self {
            auth_states: vec![auth],
            store,
            clock: Arc::new(|| DateTime::<Utc>::from(std::time::SystemTime::now())),
        }
    }

    /// Registers an additional cookie-auth principal state for multi-principal tests.
    pub fn with_additional_auth(mut self, auth: AuthState) -> Self {
        self.auth_states.push(auth);
        self
    }

    /// Overrides the wall clock for deterministic expiry and lifecycle tests.
    pub fn with_clock(mut self, clock: impl Fn() -> DateTime<Utc> + Send + Sync + 'static) -> Self {
        self.clock = Arc::new(clock);
        self
    }

    pub fn store(&self) -> &MembershipStore {
        &self.store
    }

    pub fn now_utc_string(&self) -> String {
        (self.clock)().to_rfc3339_opts(SecondsFormat::Secs, true)
    }

    /// Authenticates an incoming request's `tq_session` cookie and rejects
    /// client-supplied principal spoofing headers with HTTP `403`.
    #[allow(clippy::result_large_err)]
    pub fn authenticate_headers(
        &self,
        headers: &HeaderMap,
        instance: &str,
    ) -> Result<PrincipalId, Response> {
        authenticate_caller(&self.auth_states, headers, instance)
    }
}

/// Builds the authenticated, loopback-guarded membership and invitation router.
pub fn router(auth: AuthState, store: MembershipStore) -> Router {
    router_with_state(RoomsMembershipState::new(auth, store))
}

/// Builds the membership and invitation router from an explicit state handle.
pub fn router_with_state(state: RoomsMembershipState) -> Router {
    Router::new()
        .route(ROOM_MEMBERS_PATH, get(list_members))
        .route(
            ROOM_MEMBER_ITEM_PATH,
            patch(update_member).delete(remove_member),
        )
        .route(
            ROOM_INVITATIONS_PATH,
            get(list_invitations).post(create_invitation),
        )
        .route(ROOM_INVITATION_REVOKE_PATH, post(revoke_invitation))
        .route(INVITATION_ITEM_PATH, get(get_invitation))
        .route(INVITATION_ACCEPT_PATH, post(accept_invitation))
        .layer(middleware::from_fn(enforce_membership_request_safety))
        .with_state(state)
}

/// Reusable HTTP-boundary authorization guard for downstream room handlers
/// (posting, turn initiation, history-bounded reads, pins, policy mutations).
///
/// Rejects viewers attempting `PostMessage` or `InitiateTurn`, bots attempting
/// `InitiateTurn`, removed participants and outsiders with HTTP `403`, archived
/// write attempts with HTTP `409 room_read_only`, and expired rooms with HTTP
/// `409 room_expired` (on writes) or `403` (on reads).
pub async fn authorize_room_http_action(
    store: &MembershipStore,
    actor: &PrincipalId,
    room_id: &RoomId,
    action: RoomAction,
    now: &str,
    instance: &str,
) -> Result<AuthorizedParticipant, Response> {
    let is_write = !matches!(action, RoomAction::ReadPermittedContent);
    store
        .authorize_action(actor, room_id, action, now)
        .await
        .map_err(|error| membership_error_response(instance, error, is_write))
}

// ============================================================================
// Wire request schemas (closed: `deny_unknown_fields`, strict non-null types)
// ============================================================================

/// Wire request matching `components.schemas.RoomMemberUpdateRequest`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoomMemberUpdateRequest {
    #[serde(default, deserialize_with = "deserialize_bot_paused")]
    pub bot_paused: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_non_null_room_role")]
    pub room_role: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_u64_history_seq")]
    pub history_visible_from_seq: Option<u64>,
    #[serde(deserialize_with = "deserialize_required_roster_revision")]
    pub expected_roster_revision: ExpectedRevision,
    #[serde(default, deserialize_with = "deserialize_non_null_idempotency_key")]
    pub idempotency_key: Option<String>,
}

/// Wire request matching `components.schemas.RoomInvitationCreateRequest`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoomInvitationCreateRequest {
    pub invitee_principal_id: String,
    pub invitee_kind: String,
    pub room_role: String,
    pub history_mode: String,
    #[serde(default)]
    pub history_visible_from_seq: Option<u64>,
    #[serde(default, deserialize_with = "deserialize_non_null_expires_in_hours")]
    pub expires_in_hours: Option<u32>,
    #[serde(default, deserialize_with = "deserialize_non_null_confirm_bot")]
    pub confirm_bot_disclosure: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_non_null_roster_revision")]
    pub expected_roster_revision: Option<ExpectedRevision>,
    pub idempotency_key: String,
}

/// Wire request matching `components.schemas.RoomInvitationRevokeRequest`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoomInvitationRevokeRequest {
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_roster_revision")]
    pub expected_roster_revision: Option<ExpectedRevision>,
    pub idempotency_key: String,
}

/// Wire request matching `components.schemas.RoomInvitationAcceptRequest`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoomInvitationAcceptRequest {
    pub confirm_role_and_boundary: bool,
    #[serde(default, deserialize_with = "deserialize_non_null_invitation_code")]
    pub invitation_code: Option<String>,
    pub idempotency_key: String,
}

// ============================================================================
// Middleware & handlers
// ============================================================================

async fn enforce_membership_request_safety(request: Request, next: Next) -> Response {
    let instance = safe_membership_request_instance(request.uri().path());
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

async fn list_members(
    State(state): State<RoomsMembershipState>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let actor = match authenticate_caller(&state.auth_states, &headers, FALLBACK_MEMBERS_INSTANCE) {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let (room_id, instance) = match parse_room_sub_path(path, "members") {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };
    if uri.query().is_some() {
        return routes::validation(
            &instance,
            "$query",
            "not_allowed",
            "Query parameters are not allowed for this operation.",
        );
    }
    let now = state.now_utc_string();
    match state.store.list_members(&actor, &room_id, &now).await {
        Ok(list) => routes::json_response(StatusCode::OK, list),
        Err(error) => membership_error_response(&instance, error, false),
    }
}

async fn update_member(
    State(state): State<RoomsMembershipState>,
    path: Result<Path<(String, String)>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let actor = match authenticate_caller(&state.auth_states, &headers, FALLBACK_MEMBERS_INSTANCE) {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let (room_id, target_principal_id, instance) = match parse_room_member_path(path) {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };
    if uri.query().is_some() {
        return routes::validation(
            &instance,
            "$query",
            "not_allowed",
            "Query parameters are not allowed for this operation.",
        );
    }
    if !routes::is_application_json(&headers) {
        return routes::validation(
            &instance,
            "$body",
            "invalid_json",
            "A valid JSON request body is required.",
        );
    }
    let request: RoomMemberUpdateRequest = match parse_strict_json_body(&instance, body) {
        Ok(request) => request,
        Err(response) => return response,
    };
    let command = match build_update_member_command(
        room_id,
        actor,
        target_principal_id,
        request,
        state.now_utc_string(),
    ) {
        Ok(command) => command,
        Err(errors) => return ProblemDetails::validation(&instance, errors).into_response(),
    };
    match state.store.update_member(command).await {
        Ok(member) => routes::json_response(StatusCode::OK, member),
        Err(error) => membership_error_response(&instance, error, true),
    }
}

async fn remove_member(
    State(state): State<RoomsMembershipState>,
    path: Result<Path<(String, String)>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let actor = match authenticate_caller(&state.auth_states, &headers, FALLBACK_MEMBERS_INSTANCE) {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let (room_id, target_principal_id, instance) = match parse_room_member_path(path) {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };
    let expected_roster_revision = match parse_remove_member_query(uri.query(), &instance) {
        Ok(expected) => expected,
        Err(response) => return response,
    };

    let command = RemoveMemberCommand {
        room_id,
        actor_principal_id: actor,
        target_principal_id,
        expected_roster_revision,
        now: state.now_utc_string(),
    };
    match state.store.remove_member(command).await {
        Ok(result) => routes::json_response(StatusCode::OK, result),
        Err(error) => membership_error_response(&instance, error, true),
    }
}

async fn list_invitations(
    State(state): State<RoomsMembershipState>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let actor =
        match authenticate_caller(&state.auth_states, &headers, "/api/v1/rooms/_/invitations") {
            Ok(actor) => actor,
            Err(response) => return response,
        };
    let (room_id, instance) = match parse_room_sub_path(path, "invitations") {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };
    let status_filter = match parse_list_invitations_query(uri.query(), &instance) {
        Ok(status) => status,
        Err(response) => return response,
    };
    let now = state.now_utc_string();
    match state
        .store
        .list_invitations(&actor, &room_id, status_filter, &now)
        .await
    {
        Ok(list) => routes::json_response(StatusCode::OK, list),
        Err(error) => membership_error_response(&instance, error, false),
    }
}

async fn create_invitation(
    State(state): State<RoomsMembershipState>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let actor =
        match authenticate_caller(&state.auth_states, &headers, "/api/v1/rooms/_/invitations") {
            Ok(actor) => actor,
            Err(response) => return response,
        };
    let (room_id, instance) = match parse_room_sub_path(path, "invitations") {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };
    if uri.query().is_some() {
        return routes::validation(
            &instance,
            "$query",
            "not_allowed",
            "Query parameters are not allowed for this operation.",
        );
    }
    if !routes::is_application_json(&headers) {
        return routes::validation(
            &instance,
            "$body",
            "invalid_json",
            "A valid JSON request body is required.",
        );
    }
    let request: RoomInvitationCreateRequest = match parse_strict_json_body(&instance, body) {
        Ok(request) => request,
        Err(response) => return response,
    };
    let command =
        match build_create_invitation_command(room_id, actor, request, state.now_utc_string()) {
            Ok(command) => command,
            Err(errors) => return ProblemDetails::validation(&instance, errors).into_response(),
        };
    if command.invitee_kind == PrincipalKind::Human {
        if let Some(accounts) = state
            .auth_states
            .iter()
            .find_map(|auth| auth.accounts.as_ref())
        {
            match accounts
                .can_invite(
                    command.room_id.as_str(),
                    command.invitee_principal_id.as_str(),
                )
                .await
            {
                Ok(true) => {}
                Ok(false) => {
                    return routes::validation(
                        &instance,
                        "invitee_principal_id",
                        "invalid_identifier",
                        "Choose an enabled member and a general room.",
                    );
                }
                Err(error) => return error.into_response(),
            }
        }
    }
    match state.store.create_invitation(command).await {
        Ok(invitation) => routes::json_response(StatusCode::CREATED, invitation),
        Err(error) => membership_error_response(&instance, error, true),
    }
}

async fn revoke_invitation(
    State(state): State<RoomsMembershipState>,
    path: Result<Path<(String, String)>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let actor = match authenticate_caller(
        &state.auth_states,
        &headers,
        "/api/v1/rooms/_/invitations/_/revoke",
    ) {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let (room_id, invitation_id, instance) = match parse_room_invitation_revoke_path(path) {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };
    if uri.query().is_some() {
        return routes::validation(
            &instance,
            "$query",
            "not_allowed",
            "Query parameters are not allowed for this operation.",
        );
    }
    if !routes::is_application_json(&headers) {
        return routes::validation(
            &instance,
            "$body",
            "invalid_json",
            "A valid JSON request body is required.",
        );
    }
    let request: RoomInvitationRevokeRequest = match parse_strict_json_body(&instance, body) {
        Ok(request) => request,
        Err(response) => return response,
    };
    let command = match build_revoke_invitation_command(
        room_id,
        invitation_id,
        actor,
        request,
        state.now_utc_string(),
    ) {
        Ok(command) => command,
        Err(errors) => return ProblemDetails::validation(&instance, errors).into_response(),
    };
    match state.store.revoke_invitation(command).await {
        Ok(invitation) => routes::json_response(StatusCode::OK, invitation),
        Err(error) => membership_error_response(&instance, error, true),
    }
}

async fn get_invitation(
    State(state): State<RoomsMembershipState>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let actor =
        match authenticate_caller(&state.auth_states, &headers, FALLBACK_INVITATIONS_INSTANCE) {
            Ok(actor) => actor,
            Err(response) => return response,
        };
    let (invitation_id, instance) = match parse_invitation_path(path, None) {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };
    if uri.query().is_some() {
        return routes::validation(
            &instance,
            "$query",
            "not_allowed",
            "Query parameters are not allowed for this operation.",
        );
    }
    let now = state.now_utc_string();
    match state
        .store
        .get_invitation_preview(&actor, &invitation_id, &now)
        .await
    {
        Ok(preview) => routes::json_response(StatusCode::OK, preview),
        Err(error) => membership_error_response(&instance, error, false),
    }
}

async fn accept_invitation(
    State(state): State<RoomsMembershipState>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let actor =
        match authenticate_caller(&state.auth_states, &headers, "/api/v1/invitations/_/accept") {
            Ok(actor) => actor,
            Err(response) => return response,
        };
    let (invitation_id, instance) = match parse_invitation_path(path, Some("accept")) {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };
    if uri.query().is_some() {
        return routes::validation(
            &instance,
            "$query",
            "not_allowed",
            "Query parameters are not allowed for this operation.",
        );
    }
    if !routes::is_application_json(&headers) {
        return routes::validation(
            &instance,
            "$body",
            "invalid_json",
            "A valid JSON request body is required.",
        );
    }
    let request: RoomInvitationAcceptRequest = match parse_strict_json_body(&instance, body) {
        Ok(request) => request,
        Err(response) => return response,
    };
    let actor_for_grant = actor.clone();
    let now_for_grant = state.now_utc_string();
    let command =
        match build_accept_invitation_command(invitation_id, actor, request, now_for_grant.clone())
        {
            Ok(command) => command,
            Err(errors) => return ProblemDetails::validation(&instance, errors).into_response(),
        };
    match state.store.accept_invitation(command).await {
        Ok(result) => {
            if result.member.kind == "bot"
                && actor_for_grant.as_str() != result.member.principal_id
                && ensure_operator_accepted_bot_room_grant(
                    state.store.pool(),
                    &result.room_id,
                    &result.member.principal_id,
                    &result.member.room_role,
                    &actor_for_grant,
                    &now_for_grant,
                )
                .await
                .is_err()
            {
                return ProblemDetails::internal(&instance).into_response();
            }
            routes::json_response(StatusCode::OK, result)
        }
        Err(error) => membership_error_response(&instance, error, true),
    }
}

pub(crate) async fn ensure_operator_accepted_bot_room_grant(
    pool: &sqlx::SqlitePool,
    room_id_raw: &str,
    bot_principal_id_raw: &str,
    member_room_role: &str,
    operator_principal_id: &PrincipalId,
    updated_at: &str,
) -> Result<(), String> {
    let room_id = RoomId::parse(room_id_raw).map_err(|_| "Invalid room identifier.".to_owned())?;

    // Only the room owner may mint automatic room execution grants when admitting
    // an operator-owned bot; non-owner operators still require explicit owner grants.
    let room_owner: Option<String> =
        sqlx::query_scalar("SELECT owner_principal_id FROM rooms WHERE id = ?")
            .bind(room_id.as_str())
            .fetch_optional(pool)
            .await
            .map_err(|_| "Failed to verify room ownership for bot room grant.".to_owned())?;
    if room_owner.as_deref() != Some(operator_principal_id.as_str()) {
        return Ok(());
    }

    let bot_id_raw: Option<String> = sqlx::query_scalar(
        "SELECT bot_id FROM bots WHERE principal_id = ? AND operator_principal_id = ? AND status = 'active'",
    )
    .bind(bot_principal_id_raw)
    .bind(operator_principal_id.as_str())
    .fetch_optional(pool)
    .await
    .map_err(|_| "Failed to look up bot registration for room grant.".to_owned())?;
    let Some(bot_id_raw) = bot_id_raw else {
        return Ok(());
    };
    let bot_id = terminalq_domain::bot::BotId::parse(bot_id_raw)
        .map_err(|_| "Corrupt bot identifier.".to_owned())?;
    let bot_store = terminalq_store::runtime_bots::RuntimeBotStore::new(pool.clone());
    if bot_store
        .get_room_grant(&room_id, &bot_id)
        .await
        .map_err(|_| "Failed to read existing bot room grant.".to_owned())?
        .is_some()
    {
        return Ok(());
    }
    let detail = bot_store
        .get_bot_detail(&bot_id, None)
        .await
        .map_err(|_| "Failed to load bot definition for room grant.".to_owned())?;
    let Some(ver) = detail
        .versions
        .iter()
        .find(|v| v.version == detail.bot.current_version)
        .or_else(|| detail.versions.last())
    else {
        return Err("Bot definition has no active version for room grant.".to_owned());
    };

    // Enforce room_role bounds: viewer bots are strictly read-only (never publish/handoff).
    let is_viewer = member_room_role == "viewer";
    let allowed_capabilities = ver
        .declared_capabilities
        .iter()
        .filter_map(|raw| match raw.as_str() {
            "read_room_context" => Some(terminalq_domain::bot::BotCapability::ReadRoomContext),
            "read_memory" => Some(terminalq_domain::bot::BotCapability::ReadMemory),
            "read_documents" => Some(terminalq_domain::bot::BotCapability::ReadDocuments),
            "inspect_portfolio" => Some(terminalq_domain::bot::BotCapability::InspectPortfolio),
            "deterministic_calculation" => {
                Some(terminalq_domain::bot::BotCapability::DeterministicCalculation)
            }
            "delegate_handoff" if !is_viewer => {
                Some(terminalq_domain::bot::BotCapability::DelegateHandoff)
            }
            "publish_contribution" if !is_viewer => {
                Some(terminalq_domain::bot::BotCapability::PublishContribution)
            }
            _ => None,
        })
        .collect();
    let allowed_tool_ids = ver
        .required_tools
        .iter()
        .filter(|raw| {
            !is_viewer
                || matches!(
                    raw.as_str(),
                    "document_retrieve" | "portfolio_inspect" | "deterministic_calculate"
                )
        })
        .filter_map(|raw| terminalq_domain::bot::ToolId::parse(raw).ok())
        .collect();

    // Source policy_revision from room_settings.policy_revision (not roster_revision).
    let policy_rev_raw: Option<i64> =
        sqlx::query_scalar("SELECT policy_revision FROM room_settings WHERE room_id = ?")
            .bind(room_id.as_str())
            .fetch_optional(pool)
            .await
            .map_err(|_| "Failed to read room policy revision.".to_owned())?;
    let policy_rev_u64 = policy_rev_raw
        .and_then(|v| u64::try_from(v).ok())
        .filter(|&v| v >= 1)
        .unwrap_or(1);
    let policy_revision = terminalq_domain::ids::Revision::new(policy_rev_u64)
        .map_err(|_| "Invalid room policy revision.".to_owned())?;

    // Restrict automatic room grants strictly to local-only processing (never auto-approve
    // external destinations or paid API opt-in).
    let local_endpoint_id = ver
        .processing_policy
        .default_destination
        .endpoint_id
        .as_deref()
        .filter(|id| !id.trim().is_empty())
        .unwrap_or(terminalq_domain::bot::DEFAULT_LOCAL_ENDPOINT_ID)
        .to_owned();
    let local_only_room_policy = terminalq_store::runtime_bots::ProcessingPolicyRecord {
        default_destination: terminalq_store::runtime_bots::ProcessingDestinationRecord::local(
            local_endpoint_id.clone(),
        ),
        allowed_local_endpoints: vec![local_endpoint_id],
        selected_external_destinations: Vec::new(),
        paid_api_opt_in: false,
        paid_api_disabled_in_v1: true,
        spending_policy: None,
    };

    bot_store
        .upsert_room_grant(terminalq_store::runtime_bots::UpsertBotRoomGrantCommand {
            room_id,
            bot_id,
            granted_by_principal_id: operator_principal_id.clone(),
            policy_revision,
            expected_policy_revision: None,
            allowed_capabilities,
            allowed_tool_ids,
            room_processing_policy: local_only_room_policy,
            personal_resource_access_granted: false,
            private_publish_permission_granted: false,
            updated_at: updated_at.to_owned(),
        })
        .await
        .map(|_| ())
        .map_err(|_| "Failed to persist room execution grant for admitted bot.".to_owned())
}

// ============================================================================
// Validation & command builders
// ============================================================================

fn build_update_member_command(
    room_id: RoomId,
    actor: PrincipalId,
    target_principal_id: PrincipalId,
    request: RoomMemberUpdateRequest,
    now: String,
) -> Result<UpdateMemberCommand, Vec<ProblemFieldError>> {
    let mut errors = Vec::new();
    if request.room_role.is_none()
        && request.history_visible_from_seq.is_none()
        && request.bot_paused.is_none()
    {
        errors.push(ProblemFieldError::sanitized(
            "$body",
            "at_least_one_field_required",
            "Provide room_role, history_visible_from_seq or bot_paused.",
        ));
    }

    let room_role = match request.room_role.as_deref() {
        Some("owner") => Some(RoomMembershipRole::Owner),
        Some("member") => Some(RoomMembershipRole::Member),
        Some("viewer") => Some(RoomMembershipRole::Viewer),
        Some(_) => {
            errors.push(ProblemFieldError::sanitized(
                "room_role",
                "invalid_enum",
                "Room role must be owner, member or viewer.",
            ));
            None
        }
        None => None,
    };

    if let Some(seq) = request.history_visible_from_seq {
        if seq > i64::MAX as u64 {
            errors.push(ProblemFieldError::sanitized(
                "history_visible_from_seq",
                "out_of_range",
                "History visibility sequence exceeds supported integer range.",
            ));
        }
    }

    let idempotency_key = request
        .idempotency_key
        .as_deref()
        .and_then(|raw| parse_idempotency_key(raw, &mut errors));

    if !errors.is_empty() {
        return Err(errors);
    }

    Ok(UpdateMemberCommand {
        room_id,
        bot_paused: request.bot_paused,
        actor_principal_id: actor,
        target_principal_id,
        room_role,
        history_visible_from_seq: request.history_visible_from_seq,
        expected_roster_revision: request.expected_roster_revision.unmatchable_guard(),
        idempotency_key,
        now,
    })
}

fn build_create_invitation_command(
    room_id: RoomId,
    actor: PrincipalId,
    request: RoomInvitationCreateRequest,
    now: String,
) -> Result<CreateInvitationCommand, Vec<ProblemFieldError>> {
    let mut errors = Vec::new();

    let invitee_principal_id = if is_contract_identifier(&request.invitee_principal_id) {
        match PrincipalId::parse(request.invitee_principal_id) {
            Ok(id) => Some(id),
            Err(_) => {
                errors.push(ProblemFieldError::sanitized(
                    "invitee_principal_id",
                    "invalid_identifier",
                    "Invitee principal identifier is invalid.",
                ));
                None
            }
        }
    } else {
        errors.push(ProblemFieldError::sanitized(
            "invitee_principal_id",
            "invalid_identifier",
            "Invitee principal identifier is invalid.",
        ));
        None
    };

    let invitee_kind = match request.invitee_kind.as_str() {
        "human" => Some(PrincipalKind::Human),
        "bot" => Some(PrincipalKind::Bot),
        _ => {
            errors.push(ProblemFieldError::sanitized(
                "invitee_kind",
                "invalid_enum",
                "Invitee kind must be human or bot.",
            ));
            None
        }
    };

    let room_role = match request.room_role.as_str() {
        "member" => Some(RoomMembershipRole::Member),
        "viewer" => Some(RoomMembershipRole::Viewer),
        _ => {
            errors.push(ProblemFieldError::sanitized(
                "room_role",
                "invalid_enum",
                "Invitation role must be member or viewer.",
            ));
            None
        }
    };

    let history_mode = match request.history_mode.as_str() {
        "future_only" => Some(HistoryBoundaryMode::FutureOnly),
        "explicit_range" => Some(HistoryBoundaryMode::ExplicitRange),
        _ => {
            errors.push(ProblemFieldError::sanitized(
                "history_mode",
                "invalid_enum",
                "History mode must be future_only or explicit_range.",
            ));
            None
        }
    };

    match history_mode {
        Some(HistoryBoundaryMode::FutureOnly) => {
            if request.history_visible_from_seq.is_some() {
                errors.push(ProblemFieldError::sanitized(
                    "history_visible_from_seq",
                    "not_allowed",
                    "Future-only invitations must omit or nullify history_visible_from_seq.",
                ));
            }
        }
        Some(HistoryBoundaryMode::ExplicitRange) => match request.history_visible_from_seq {
            None => errors.push(ProblemFieldError::sanitized(
                "history_visible_from_seq",
                "required",
                "Explicit-range invitations must specify history_visible_from_seq.",
            )),
            Some(seq) if seq > i64::MAX as u64 => errors.push(ProblemFieldError::sanitized(
                "history_visible_from_seq",
                "out_of_range",
                "History visibility sequence exceeds supported integer range.",
            )),
            Some(_) => {}
        },
        None => {}
    }

    if let Some(hours) = request.expires_in_hours {
        if !(MIN_INVITATION_EXPIRES_IN_HOURS..=MAX_INVITATION_EXPIRES_IN_HOURS).contains(&hours) {
            errors.push(ProblemFieldError::sanitized(
                "expires_in_hours",
                "out_of_range",
                "Invitation expiry must be between 1 and 168 hours.",
            ));
        }
    }

    if invitee_kind == Some(PrincipalKind::Bot) && request.confirm_bot_disclosure != Some(true) {
        errors.push(ProblemFieldError::sanitized(
            "confirm_bot_disclosure",
            "confirmation_required",
            "Owner confirmation of bot disclosure (confirm_bot_disclosure: true) is required.",
        ));
    }

    let idempotency_key = parse_idempotency_key(&request.idempotency_key, &mut errors);

    if !errors.is_empty() {
        return Err(errors);
    }

    Ok(CreateInvitationCommand {
        room_id,
        actor_principal_id: actor,
        invitee_principal_id: invitee_principal_id.expect("validated invitee_principal_id"),
        invitee_kind: invitee_kind.expect("validated invitee_kind"),
        room_role: room_role.expect("validated room_role"),
        history_mode: history_mode.expect("validated history_mode"),
        history_visible_from_seq: request.history_visible_from_seq,
        history_visible_through_seq: None,
        expires_in_hours: request.expires_in_hours,
        confirm_bot_disclosure: request.confirm_bot_disclosure,
        expected_roster_revision: request
            .expected_roster_revision
            .map(ExpectedRevision::unmatchable_guard),
        idempotency_key: idempotency_key.expect("validated idempotency_key"),
        now,
    })
}

fn build_revoke_invitation_command(
    room_id: RoomId,
    invitation_id: InvitationId,
    actor: PrincipalId,
    request: RoomInvitationRevokeRequest,
    now: String,
) -> Result<RevokeInvitationCommand, Vec<ProblemFieldError>> {
    let mut errors = Vec::new();
    if let Some(reason) = request.reason.as_deref() {
        if reason.chars().count() > MAX_REASON_CHARS {
            errors.push(ProblemFieldError::sanitized(
                "reason",
                "invalid_length",
                "Revocation reason must be at most 240 characters.",
            ));
        }
    }
    let idempotency_key = parse_idempotency_key(&request.idempotency_key, &mut errors);
    if !errors.is_empty() {
        return Err(errors);
    }
    Ok(RevokeInvitationCommand {
        room_id,
        invitation_id,
        actor_principal_id: actor,
        reason: request.reason,
        expected_roster_revision: request
            .expected_roster_revision
            .map(ExpectedRevision::unmatchable_guard),
        idempotency_key: idempotency_key.expect("validated idempotency_key"),
        now,
    })
}

fn build_accept_invitation_command(
    invitation_id: InvitationId,
    actor: PrincipalId,
    request: RoomInvitationAcceptRequest,
    now: String,
) -> Result<AcceptInvitationCommand, Vec<ProblemFieldError>> {
    let mut errors = Vec::new();
    if !request.confirm_role_and_boundary {
        errors.push(ProblemFieldError::sanitized(
            "confirm_role_and_boundary",
            "confirmation_required",
            "Explicit confirmation of role and history boundary (confirm_role_and_boundary: true) is required.",
        ));
    }
    if let Some(code) = request.invitation_code.as_deref() {
        if !is_valid_invitation_code(code) {
            errors.push(ProblemFieldError::sanitized(
                "invitation_code",
                "invalid_format",
                "Invitation reference code format is invalid.",
            ));
        }
    }
    let idempotency_key = parse_idempotency_key(&request.idempotency_key, &mut errors);
    if !errors.is_empty() {
        return Err(errors);
    }
    Ok(AcceptInvitationCommand {
        invitation_id,
        actor_principal_id: actor,
        confirm_role_and_boundary: request.confirm_role_and_boundary,
        invitation_code: request.invitation_code,
        idempotency_key: idempotency_key.expect("validated idempotency_key"),
        now,
    })
}

fn parse_idempotency_key(raw: &str, errors: &mut Vec<ProblemFieldError>) -> Option<IdempotencyKey> {
    match IdempotencyKey::parse(raw) {
        Ok(key) => Some(key),
        Err(_) => {
            errors.push(ProblemFieldError::sanitized(
                "idempotency_key",
                "invalid_format",
                "Idempotency key must contain 8 to 128 contract-safe characters.",
            ));
            None
        }
    }
}

// ============================================================================
// Auth, path & query parsers
// ============================================================================

#[allow(clippy::result_large_err)]
fn authenticate_caller(
    auth_states: &[AuthState],
    headers: &HeaderMap,
    instance: &str,
) -> Result<PrincipalId, Response> {
    let session = auth_states
        .iter()
        .find_map(|auth| routes::authenticated_session(auth, headers));
    let Some(session) = session else {
        return Err(routes::unauthorized(instance));
    };
    let spoofed = extract_client_supplied_principals(headers);
    if spoofed
        .iter()
        .any(|claimed| *claimed != session.principal.principal_id)
    {
        return Err(ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response());
    }
    PrincipalId::parse(session.principal.principal_id).map_err(|_| routes::unauthorized(instance))
}

#[allow(clippy::result_large_err)]
fn parse_room_sub_path(
    path: Result<Path<String>, PathRejection>,
    sub: &'static str,
) -> Result<(RoomId, String), Response> {
    let fallback = format!("/api/v1/rooms/_/{sub}");
    let raw_room_id = match path {
        Ok(Path(room_id)) => room_id,
        Err(_) => {
            return Err(routes::validation(
                &fallback,
                "room_id",
                "invalid_identifier",
                "Room identifier is invalid.",
            ));
        }
    };
    let instance = format!("/api/v1/rooms/{raw_room_id}/{sub}");
    if instance.len() > MAX_INSTANCE_BYTES || !is_contract_identifier(&raw_room_id) {
        return Err(routes::validation(
            &fallback,
            "room_id",
            "invalid_identifier",
            "Room identifier is invalid.",
        ));
    }
    let Ok(room_id) = routes::parse_contract_room_id(&raw_room_id) else {
        return Err(routes::validation(
            &fallback,
            "room_id",
            "invalid_identifier",
            "Room identifier is invalid.",
        ));
    };
    Ok((room_id, instance))
}

#[allow(clippy::result_large_err)]
fn parse_room_member_path(
    path: Result<Path<(String, String)>, PathRejection>,
) -> Result<(RoomId, PrincipalId, String), Response> {
    let (raw_room_id, raw_principal_id) = match path {
        Ok(Path(pair)) => pair,
        Err(_) => {
            return Err(routes::validation(
                FALLBACK_MEMBERS_INSTANCE,
                "room_id",
                "invalid_identifier",
                "Room or principal identifier is invalid.",
            ));
        }
    };
    let Ok(room_id) = routes::parse_contract_room_id(&raw_room_id) else {
        return Err(routes::validation(
            FALLBACK_MEMBERS_INSTANCE,
            "room_id",
            "invalid_identifier",
            "Room identifier is invalid.",
        ));
    };
    if !is_contract_identifier(&raw_principal_id) {
        let fallback = safe_truncated_instance(
            format!("/api/v1/rooms/{raw_room_id}/members"),
            FALLBACK_MEMBERS_INSTANCE,
        );
        return Err(routes::validation(
            &fallback,
            "principal_id",
            "invalid_identifier",
            "Principal identifier is invalid.",
        ));
    }
    let Ok(principal_id) = PrincipalId::parse(raw_principal_id.clone()) else {
        let fallback = safe_truncated_instance(
            format!("/api/v1/rooms/{raw_room_id}/members"),
            FALLBACK_MEMBERS_INSTANCE,
        );
        return Err(routes::validation(
            &fallback,
            "principal_id",
            "invalid_identifier",
            "Principal identifier is invalid.",
        ));
    };
    let candidate = format!("/api/v1/rooms/{raw_room_id}/members/{raw_principal_id}");
    let instance = safe_truncated_instance(candidate, FALLBACK_MEMBERS_INSTANCE);
    Ok((room_id, principal_id, instance))
}

#[allow(clippy::result_large_err)]
fn parse_room_invitation_revoke_path(
    path: Result<Path<(String, String)>, PathRejection>,
) -> Result<(RoomId, InvitationId, String), Response> {
    let fallback = "/api/v1/rooms/_/invitations/_/revoke";
    let (raw_room_id, raw_invitation_id) = match path {
        Ok(Path(pair)) => pair,
        Err(_) => {
            return Err(routes::validation(
                fallback,
                "room_id",
                "invalid_identifier",
                "Room or invitation identifier is invalid.",
            ));
        }
    };
    let Ok(room_id) = routes::parse_contract_room_id(&raw_room_id) else {
        return Err(routes::validation(
            fallback,
            "room_id",
            "invalid_identifier",
            "Room identifier is invalid.",
        ));
    };
    if !is_contract_identifier(&raw_invitation_id) {
        return Err(routes::validation(
            fallback,
            "invitation_id",
            "invalid_identifier",
            "Invitation identifier is invalid.",
        ));
    }
    let Ok(invitation_id) = InvitationId::parse(raw_invitation_id.clone()) else {
        return Err(routes::validation(
            fallback,
            "invitation_id",
            "invalid_identifier",
            "Invitation identifier is invalid.",
        ));
    };
    let candidate = format!("/api/v1/rooms/{raw_room_id}/invitations/{raw_invitation_id}/revoke");
    let instance = safe_truncated_instance(candidate, fallback);
    Ok((room_id, invitation_id, instance))
}

#[allow(clippy::result_large_err)]
fn parse_invitation_path(
    path: Result<Path<String>, PathRejection>,
    suffix: Option<&'static str>,
) -> Result<(InvitationId, String), Response> {
    let fallback = match suffix {
        Some(sub) => format!("/api/v1/invitations/_/{sub}"),
        None => FALLBACK_INVITATIONS_INSTANCE.to_owned(),
    };
    let raw_id = match path {
        Ok(Path(id)) => id,
        Err(_) => {
            return Err(routes::validation(
                &fallback,
                "invitation_id",
                "invalid_identifier",
                "Invitation identifier is invalid.",
            ));
        }
    };
    if !is_contract_identifier(&raw_id) {
        return Err(routes::validation(
            &fallback,
            "invitation_id",
            "invalid_identifier",
            "Invitation identifier is invalid.",
        ));
    }
    let Ok(invitation_id) = InvitationId::parse(raw_id.clone()) else {
        return Err(routes::validation(
            &fallback,
            "invitation_id",
            "invalid_identifier",
            "Invitation identifier is invalid.",
        ));
    };
    let candidate = match suffix {
        Some(sub) => format!("/api/v1/invitations/{raw_id}/{sub}"),
        None => format!("/api/v1/invitations/{raw_id}"),
    };
    let instance = safe_truncated_instance(candidate, &fallback);
    Ok((invitation_id, instance))
}

#[allow(clippy::result_large_err)]
fn parse_remove_member_query(query: Option<&str>, instance: &str) -> Result<Option<u64>, Response> {
    let Some(raw_query) = query else {
        return Ok(None);
    };
    if raw_query.is_empty() {
        return Ok(None);
    }
    let mut expected: Option<u64> = None;
    for pair in raw_query.split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            return Err(routes::validation(
                instance,
                "$query",
                "invalid_query",
                "Query parameter syntax is invalid.",
            ));
        };
        if key != "expected_roster_revision" {
            return Err(routes::validation(
                instance,
                "$query",
                "not_allowed",
                "Unsupported query parameter for this operation.",
            ));
        }
        if expected.is_some() {
            return Err(routes::validation(
                instance,
                "expected_roster_revision",
                "duplicate_query_parameter",
                "expected_roster_revision must not be repeated.",
            ));
        }
        if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
            return Err(routes::validation(
                instance,
                "expected_roster_revision",
                "invalid_integer",
                "expected_roster_revision must be a non-negative integer.",
            ));
        }
        // Match ExpectedRevision::AboveU64.unmatchable_guard() so out-of-range
        // non-negative integer guards consistently map to 409 stale_roster_revision.
        let parsed = value.parse::<u64>().unwrap_or(u64::MAX);
        expected = Some(parsed);
    }
    Ok(expected)
}

#[allow(clippy::result_large_err)]
fn parse_list_invitations_query(
    query: Option<&str>,
    instance: &str,
) -> Result<Option<RoomInvitationStatus>, Response> {
    let Some(raw_query) = query else {
        return Ok(None);
    };
    if raw_query.is_empty() {
        return Ok(None);
    }
    let mut status_filter: Option<RoomInvitationStatus> = None;
    for pair in raw_query.split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            return Err(routes::validation(
                instance,
                "$query",
                "invalid_query",
                "Query parameter syntax is invalid.",
            ));
        };
        if key != "status" {
            return Err(routes::validation(
                instance,
                "$query",
                "not_allowed",
                "Unsupported query parameter for this operation.",
            ));
        }
        if status_filter.is_some() {
            return Err(routes::validation(
                instance,
                "status",
                "duplicate_query_parameter",
                "status query parameter must not be repeated.",
            ));
        }
        let parsed = match value {
            "pending" => RoomInvitationStatus::Pending,
            "accepted" => RoomInvitationStatus::Accepted,
            "revoked" => RoomInvitationStatus::Revoked,
            "expired" => RoomInvitationStatus::Expired,
            _ => {
                return Err(routes::validation(
                    instance,
                    "status",
                    "invalid_enum",
                    "Invitation status filter must be pending, accepted, revoked or expired.",
                ));
            }
        };
        status_filter = Some(parsed);
    }
    Ok(status_filter)
}

fn safe_truncated_instance(candidate: String, fallback: &str) -> String {
    if candidate.len() <= MAX_INSTANCE_BYTES {
        candidate
    } else {
        fallback.to_owned()
    }
}

fn safe_membership_request_instance(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("/api/v1/invitations/") {
        let mut segments = rest.split('/');
        let first = segments.next().unwrap_or("");
        let second = segments.next();
        let third = segments.next();
        if third.is_none() && is_contract_identifier(first) {
            return match second {
                None => safe_truncated_instance(
                    format!("/api/v1/invitations/{first}"),
                    FALLBACK_INVITATIONS_INSTANCE,
                ),
                Some("accept") => safe_truncated_instance(
                    format!("/api/v1/invitations/{first}/accept"),
                    "/api/v1/invitations/_/accept",
                ),
                _ => FALLBACK_INVITATIONS_INSTANCE.to_owned(),
            };
        }
        return FALLBACK_INVITATIONS_INSTANCE.to_owned();
    }
    if let Some(rest) = path.strip_prefix("/api/v1/rooms/") {
        let parts: Vec<&str> = rest.split('/').collect();
        if parts.len() >= 2 && routes::parse_contract_room_id(parts[0]).is_ok() {
            match parts.as_slice() {
                [room, "members"] => {
                    return safe_truncated_instance(
                        format!("/api/v1/rooms/{room}/members"),
                        FALLBACK_MEMBERS_INSTANCE,
                    );
                }
                [room, "members", principal] if is_contract_identifier(principal) => {
                    return safe_truncated_instance(
                        format!("/api/v1/rooms/{room}/members/{principal}"),
                        FALLBACK_MEMBERS_INSTANCE,
                    );
                }
                [room, "invitations"] => {
                    return safe_truncated_instance(
                        format!("/api/v1/rooms/{room}/invitations"),
                        "/api/v1/rooms/_/invitations",
                    );
                }
                [room, "invitations", inv, "revoke"] if is_contract_identifier(inv) => {
                    return safe_truncated_instance(
                        format!("/api/v1/rooms/{room}/invitations/{inv}/revoke"),
                        "/api/v1/rooms/_/invitations/_/revoke",
                    );
                }
                _ => {}
            }
        }
    }
    FALLBACK_MEMBERS_INSTANCE.to_owned()
}

fn membership_error_response(
    instance: &str,
    error: MembershipStoreError,
    allow_conflict_expired: bool,
) -> Response {
    match error {
        MembershipStoreError::Validation(errors) => {
            let field_errors = errors
                .into_iter()
                .map(|err| ProblemFieldError::sanitized(err.field, err.code, err.message))
                .collect();
            ProblemDetails::validation(instance, field_errors).into_response()
        }
        MembershipStoreError::Conflict { code } => room_conflict_response(code, instance),
        MembershipStoreError::RoomExpired => {
            if allow_conflict_expired {
                room_conflict_response(RoomConflictCode::RoomExpired, instance)
            } else {
                ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response()
            }
        }
        MembershipStoreError::Forbidden => {
            ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response()
        }
        MembershipStoreError::RoomNotFound => {
            ProblemDetails::not_found(NotFoundCode::RoomNotFound, instance).into_response()
        }
        MembershipStoreError::NotFound => {
            ProblemDetails::not_found(NotFoundCode::NotFound, instance).into_response()
        }
        MembershipStoreError::Storage(_) => ProblemDetails::unavailable(instance).into_response(),
        MembershipStoreError::CorruptData(_) => routes::internal_problem(instance),
    }
}

// ============================================================================
// Strict duplicate-key JSON parser & non-null deserializers (HTTP 400, never 422)
// ============================================================================

struct StrictNoDuplicateKeys;

impl<'de> Deserialize<'de> for StrictNoDuplicateKeys {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct StrictVisitor;

        impl<'de> Visitor<'de> for StrictVisitor {
            type Value = StrictNoDuplicateKeys;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a valid JSON value without duplicate object keys")
            }

            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(StrictNoDuplicateKeys)
            }

            fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                Ok(StrictNoDuplicateKeys)
            }

            fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                Ok(StrictNoDuplicateKeys)
            }

            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(StrictNoDuplicateKeys)
            }

            fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                Ok(StrictNoDuplicateKeys)
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(StrictNoDuplicateKeys)
            }

            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(StrictNoDuplicateKeys)
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                while seq.next_element::<StrictNoDuplicateKeys>()?.is_some() {}
                Ok(StrictNoDuplicateKeys)
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut seen = HashSet::new();
                while let Some(key) = map.next_key::<String>()? {
                    if !seen.insert(key) {
                        return Err(serde::de::Error::custom("duplicate_json_key"));
                    }
                    let _: StrictNoDuplicateKeys = map.next_value()?;
                }
                Ok(StrictNoDuplicateKeys)
            }
        }

        deserializer.deserialize_any(StrictVisitor)
    }
}

#[allow(clippy::result_large_err)]
fn parse_strict_json_body<T: DeserializeOwned>(
    instance: &str,
    body: Result<Bytes, BytesRejection>,
) -> Result<T, Response> {
    let bytes = match body {
        Ok(bytes) => bytes,
        Err(_) => {
            return Err(routes::validation(
                instance,
                "$body",
                "invalid_json",
                "A valid JSON request body is required.",
            ));
        }
    };
    if bytes.is_empty() || bytes.len() > MAX_JSON_BODY_BYTES {
        return Err(routes::validation(
            instance,
            "$body",
            "invalid_json",
            "Request body must be non-empty JSON within the allowed size limit.",
        ));
    }
    if let Err(error) = serde_json::from_slice::<StrictNoDuplicateKeys>(&bytes) {
        if error.to_string().contains("duplicate_json_key") {
            return Err(routes::validation(
                instance,
                "$body",
                "duplicate_key",
                "Request JSON must not contain duplicate object keys.",
            ));
        }
        return Err(routes::validation(
            instance,
            "$body",
            "invalid_json",
            "A valid JSON request body is required.",
        ));
    }
    serde_json::from_slice::<T>(&bytes).map_err(|error| serde_error_problem(instance, &error))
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
    if text.contains(INVALID_ROSTER_REVISION_MARKER) {
        return routes::validation(
            instance,
            "expected_roster_revision",
            "invalid_type",
            "Expected roster revision must be a non-negative integer.",
        );
    }
    if text.contains(INVALID_ROOM_ROLE_MARKER) {
        return routes::validation(
            instance,
            "room_role",
            "invalid_type",
            "Room role must be a string when present.",
        );
    }
    if text.contains(INVALID_HISTORY_SEQ_MARKER) {
        return routes::validation(
            instance,
            "history_visible_from_seq",
            "invalid_type",
            "History visibility sequence must be a non-negative integer when present.",
        );
    }
    if text.contains(INVALID_IDEMPOTENCY_KEY_MARKER) {
        return routes::validation(
            instance,
            "idempotency_key",
            "invalid_type",
            "Idempotency key must be a string when present.",
        );
    }
    if text.contains(INVALID_EXPIRES_IN_HOURS_MARKER) {
        return routes::validation(
            instance,
            "expires_in_hours",
            "invalid_type",
            "Invitation expiry hours must be an integer when present.",
        );
    }
    if text.contains(INVALID_CONFIRM_BOT_MARKER) {
        return routes::validation(
            instance,
            "confirm_bot_disclosure",
            "invalid_type",
            "Bot disclosure confirmation must be a boolean when present.",
        );
    }
    if text.contains(INVALID_INVITATION_CODE_MARKER) {
        return routes::validation(
            instance,
            "invitation_code",
            "invalid_type",
            "Invitation code must be a string when present.",
        );
    }
    routes::validation(
        instance,
        "$body",
        "invalid_json",
        "A valid JSON request body is required.",
    )
}

fn deserialize_required_roster_revision<'de, D>(
    deserializer: D,
) -> Result<ExpectedRevision, D::Error>
where
    D: Deserializer<'de>,
{
    deserialize_non_null_revision(deserializer)
        .map_err(|_| serde::de::Error::custom(INVALID_ROSTER_REVISION_MARKER))?
        .ok_or_else(|| serde::de::Error::custom(INVALID_ROSTER_REVISION_MARKER))
}

fn deserialize_non_null_roster_revision<'de, D>(
    deserializer: D,
) -> Result<Option<ExpectedRevision>, D::Error>
where
    D: Deserializer<'de>,
{
    deserialize_non_null_revision(deserializer)
        .map_err(|_| serde::de::Error::custom(INVALID_ROSTER_REVISION_MARKER))
}

fn deserialize_non_null_room_role<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    String::deserialize(deserializer)
        .map(Some)
        .map_err(|_| serde::de::Error::custom(INVALID_ROOM_ROLE_MARKER))
}

fn deserialize_non_null_u64_history_seq<'de, D>(deserializer: D) -> Result<Option<u64>, D::Error>
where
    D: Deserializer<'de>,
{
    u64::deserialize(deserializer)
        .map(Some)
        .map_err(|_| serde::de::Error::custom(INVALID_HISTORY_SEQ_MARKER))
}

fn deserialize_non_null_idempotency_key<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    String::deserialize(deserializer)
        .map(Some)
        .map_err(|_| serde::de::Error::custom(INVALID_IDEMPOTENCY_KEY_MARKER))
}

fn deserialize_non_null_expires_in_hours<'de, D>(deserializer: D) -> Result<Option<u32>, D::Error>
where
    D: Deserializer<'de>,
{
    u32::deserialize(deserializer)
        .map(Some)
        .map_err(|_| serde::de::Error::custom(INVALID_EXPIRES_IN_HOURS_MARKER))
}

fn deserialize_bot_paused<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<bool>, D::Error> {
    bool::deserialize(deserializer).map(Some)
}

fn deserialize_non_null_confirm_bot<'de, D>(deserializer: D) -> Result<Option<bool>, D::Error>
where
    D: Deserializer<'de>,
{
    bool::deserialize(deserializer)
        .map(Some)
        .map_err(|_| serde::de::Error::custom(INVALID_CONFIRM_BOT_MARKER))
}

fn deserialize_non_null_invitation_code<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    String::deserialize(deserializer)
        .map(Some)
        .map_err(|_| serde::de::Error::custom(INVALID_INVITATION_CODE_MARKER))
}
