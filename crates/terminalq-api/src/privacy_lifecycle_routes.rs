//! Authenticated `/api/v1/me/exports` REST route and composed memory-lifecycle
//! router (`terminalq-04-memory-services:T409`).
//!
//! Enforces R013, R018 and D006/D009:
//! - Strictly non-overlapping with `crate::memory_routes::router` and
//!   `crate::services_disclosure_routes::router` so `T410` can merge all PRD-4
//!   privacy sub-routers cleanly in `crate::server`.
//! - Exposes [`compose_memory_lifecycle_router`] pairing `memory_routes::router`
//!   (`GET/POST /api/v1/memories`, `PATCH /api/v1/memories/{memory_id}`,
//!   `POST /api/v1/memories/{memory_id}/correct`, suggestions, forgetting) with
//!   `POST /api/v1/me/exports`.
//! - Enforces `cookieAuth`, loopback `Host`/`Origin`, `Cache-Control: no-store`,
//!   `X-Content-Type-Options: nosniff`, spoof-header rejection, bot fail-closed
//!   HTTP `403`, strict duplicate-key JSON rejection returning HTTP `400`
//!   `ValidationProblem` (never `422`), and HTTP `409 PrivacyConflictProblem`
//!   on idempotency-key payload mismatches or post-revocation replay attempts.

#![forbid(unsafe_code)]

use crate::auth::{AuthState, Session};
use crate::errors::{ForbiddenCode, NotFoundCode, ProblemDetails, ProblemFieldError};
use crate::memory_routes::{self, MemoryRoutesState};
use crate::policy_guard::{
    apply_no_store_headers, extract_client_supplied_principals, validate_loopback_host_and_origin,
};
use crate::routes;
use crate::services_disclosure_routes::privacy_conflict_response;
use axum::Router;
use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use chrono::{DateTime, SecondsFormat, Utc};
use serde::de::{DeserializeOwned, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::sync::{Arc, Mutex};
use terminalq_domain::bot::BotId;
use terminalq_domain::bot_run::BotRunId;
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::ids::{IdempotencyKey, Revision};
use terminalq_domain::memory::MemoryScope;
use terminalq_domain::policy::{
    BotActionAttribution, CallerIdentity, CallerResolutionInput, OperationKind, PolicyService,
    PrincipalRole, ProtectedSurface, ResolvedCaller,
};
use terminalq_domain::room::RoomId;
use terminalq_store::memory_lifecycle::{
    ExportMemoriesRequest, MemoryLifecycleStore, PrivacyExportFormat,
};
use terminalq_store::memory_store::{MemoryStore, MemoryStoreError, parse_memory_scope};
use terminalq_store::service_bindings::PrivacyConflictCode;

const ME_EXPORTS_PATH: &str = "/api/v1/me/exports";
const MAX_JSON_BODY_BYTES: usize = 64 * 1024;
const MAX_IDEMPOTENCY_ENTRIES: usize = 1_024;

// ============================================================================
// Bounded revocation-aware export idempotency cache
// ============================================================================

#[derive(Clone)]
enum CachedExportOutcome {
    Response(serde_json::Value),
    Revoked,
}

#[derive(Clone)]
struct CachedExportEntry {
    fingerprint: [u8; 32],
    revocation_epoch: u64,
    outcome: CachedExportOutcome,
}

#[derive(Default)]
struct BoundedExportIdempotencyMap {
    order: VecDeque<(String, String)>,
    entries: HashMap<(String, String), CachedExportEntry>,
    in_flight_locks: HashMap<(String, String), Arc<tokio::sync::Mutex<()>>>,
    owner_generations: HashMap<String, u64>,
}

impl BoundedExportIdempotencyMap {
    fn get(&self, key: &(String, String)) -> Option<&CachedExportEntry> {
        self.entries.get(key)
    }

    fn owner_generation(&self, owner_principal_id: &str) -> u64 {
        self.owner_generations
            .get(owner_principal_id)
            .copied()
            .unwrap_or(0)
    }

    fn bump_owner_generation(&mut self, owner_principal_id: &str) {
        let generation = self
            .owner_generations
            .entry(owner_principal_id.to_owned())
            .or_insert(0);
        *generation = generation.saturating_add(1);
    }

    fn key_lock(&mut self, key: (String, String)) -> Arc<tokio::sync::Mutex<()>> {
        if self.in_flight_locks.len() >= MAX_IDEMPOTENCY_ENTRIES
            && !self.in_flight_locks.contains_key(&key)
        {
            self.in_flight_locks
                .retain(|_, lock| Arc::strong_count(lock) > 1);
        }
        Arc::clone(
            self.in_flight_locks
                .entry(key)
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        )
    }

    fn insert(
        &mut self,
        key: (String, String),
        expected_generation: u64,
        mut entry: CachedExportEntry,
    ) {
        if self.owner_generation(&key.0) != expected_generation {
            entry.outcome = CachedExportOutcome::Revoked;
        }
        if !self.entries.contains_key(&key) {
            if self.entries.len() >= MAX_IDEMPOTENCY_ENTRIES {
                if let Some(oldest) = self.order.pop_front() {
                    self.entries.remove(&oldest);
                }
            }
            self.order.push_back(key.clone());
        }
        self.entries.insert(key, entry);
    }

    fn has_live_entries_for_owner(&self, owner_principal_id: &str) -> bool {
        self.entries.iter().any(|((owner, _), entry)| {
            owner == owner_principal_id && matches!(entry.outcome, CachedExportOutcome::Response(_))
        })
    }

    fn sweep_stale_owner_epochs(&mut self, owner_principal_id: &str, current_epoch: u64) {
        let mut revoked_any = false;
        for ((owner, _), entry) in &mut self.entries {
            if owner == owner_principal_id && entry.revocation_epoch != current_epoch {
                if !matches!(entry.outcome, CachedExportOutcome::Revoked) {
                    revoked_any = true;
                }
                entry.outcome = CachedExportOutcome::Revoked;
            }
        }
        if revoked_any {
            self.bump_owner_generation(owner_principal_id);
        }
    }

    fn invalidate_owner(&mut self, owner_principal_id: &str) {
        self.bump_owner_generation(owner_principal_id);
        for ((owner, _), entry) in &mut self.entries {
            if owner == owner_principal_id {
                entry.outcome = CachedExportOutcome::Revoked;
            }
        }
    }
}

type ExportIdempotencyCache = Arc<Mutex<BoundedExportIdempotencyMap>>;

// ============================================================================
// Shared route state & routers
// ============================================================================

/// Shared state for `/api/v1/me/exports` (extended by `T410` for deletions).
#[derive(Clone)]
pub struct PrivacyLifecycleRoutesState {
    auth: AuthState,
    lifecycle_store: MemoryLifecycleStore,
    clock: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>,
    idempotency: ExportIdempotencyCache,
}

impl PrivacyLifecycleRoutesState {
    pub fn new(auth: AuthState, lifecycle_store: MemoryLifecycleStore) -> Self {
        Self {
            auth,
            lifecycle_store,
            clock: Arc::new(|| DateTime::<Utc>::from(std::time::SystemTime::now())),
            idempotency: Arc::new(Mutex::new(BoundedExportIdempotencyMap::default())),
        }
    }

    /// Builds [`PrivacyLifecycleRoutesState`] directly from an existing [`MemoryStore`].
    pub fn from_memory_store(auth: AuthState, memory_store: MemoryStore) -> Self {
        Self::new(auth, MemoryLifecycleStore::new(memory_store))
    }

    /// Overrides the wall clock for deterministic export and expiry tests.
    pub fn with_clock(mut self, clock: impl Fn() -> DateTime<Utc> + Send + Sync + 'static) -> Self {
        self.clock = Arc::new(clock);
        self
    }

    pub fn auth(&self) -> &AuthState {
        &self.auth
    }

    pub fn lifecycle_store(&self) -> &MemoryLifecycleStore {
        &self.lifecycle_store
    }

    pub fn memory_store(&self) -> &MemoryStore {
        self.lifecycle_store.memory_store()
    }

    /// Scrubs any cached export payloads held in RAM for `owner_principal_id`
    /// so forgotten memories can never be replayed from in-memory caches.
    pub fn invalidate_for_owner(&self, owner_principal_id: &str) {
        if let Ok(mut guard) = self.idempotency.lock() {
            guard.invalidate_owner(owner_principal_id);
        }
    }

    /// Returns true if any non-revoked export response payload is currently
    /// cached in RAM for `owner_principal_id`.
    pub fn has_cached_exports_for_owner(&self, owner_principal_id: &str) -> bool {
        self.idempotency
            .lock()
            .ok()
            .is_some_and(|guard| guard.has_live_entries_for_owner(owner_principal_id))
    }

    fn now_utc(&self) -> DateTime<Utc> {
        (self.clock)()
    }

    fn now_utc_string(&self) -> String {
        self.now_utc().to_rfc3339_opts(SecondsFormat::Secs, true)
    }

    fn now_epoch_ms(&self) -> u64 {
        u64::try_from(self.now_utc().timestamp_millis().max(0)).unwrap_or(0)
    }
}

/// Builds the authenticated, loopback-guarded REST router for
/// `POST /api/v1/me/exports`.
///
/// Strictly non-overlapping with `crate::memory_routes::router` and
/// `crate::services_disclosure_routes::router`; safe to merge alongside both.
pub fn router(state: PrivacyLifecycleRoutesState) -> Router {
    Router::new()
        .route(ME_EXPORTS_PATH, post(create_privacy_export))
        .layer(middleware::from_fn(enforce_lifecycle_request_safety))
        .with_state(state)
}

/// Composes `crate::memory_routes::router` (`/api/v1/memories*` including
/// `PATCH /api/v1/memories/{memory_id}`, `POST /api/v1/memories/{memory_id}/correct`,
/// suggestions and forgetting) with [`router`] (`POST /api/v1/me/exports`)
/// without route collisions, automatically scrubbing cached owner export
/// payloads from RAM whenever `DELETE /api/v1/memories/{memory_id}` succeeds.
pub fn compose_memory_lifecycle_router(
    memory_state: MemoryRoutesState,
    lifecycle_state: PrivacyLifecycleRoutesState,
) -> Router {
    let scrub_state = lifecycle_state.clone();
    memory_routes::router(memory_state)
        .merge(router(lifecycle_state))
        .layer(middleware::from_fn_with_state(
            scrub_state,
            scrub_cached_exports_on_memory_forget,
        ))
}

async fn scrub_cached_exports_on_memory_forget(
    State(state): State<PrivacyLifecycleRoutesState>,
    request: Request,
    next: Next,
) -> Response {
    let forget_owner = if *request.method() == axum::http::Method::DELETE
        && is_memory_item_delete_path(request.uri().path())
    {
        routes::authenticated_session(&state.auth, request.headers())
            .filter(|session| session.principal.kind == "human")
            .map(|session| session.principal.principal_id.to_owned())
    } else {
        None
    };

    let response = next.run(request).await;
    if response.status().is_success() {
        if let Some(owner_id) = forget_owner {
            state.invalidate_for_owner(&owner_id);
        }
    }
    response
}

fn is_memory_item_delete_path(path: &str) -> bool {
    path.strip_prefix("/api/v1/memories/")
        .is_some_and(|rest| !rest.is_empty() && !rest.contains('/'))
}

async fn enforce_lifecycle_request_safety(request: Request, next: Next) -> Response {
    let instance = safe_lifecycle_request_instance(request.uri().path());
    if let Err(code) = validate_loopback_host_and_origin(request.headers(), request.method()) {
        let mut response = ProblemDetails::forbidden(code, &instance).into_response();
        apply_no_store_headers(&mut response);
        return response;
    }
    let mut response = next.run(request).await;
    apply_no_store_headers(&mut response);
    response
}

// ============================================================================
// Wire DTO matching contracts/openapi.yaml#/components/schemas/PrivacyExportRequest
// ============================================================================

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct PrivacyExportWireRequest {
    format: String,
    #[serde(default, deserialize_with = "deserialize_non_null_vec_string")]
    scopes: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_non_null_bool")]
    include_superseded: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_non_null_bool")]
    include_excluded: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_non_null_string")]
    idempotency_key: Option<String>,
}

// ============================================================================
// POST /api/v1/me/exports (`privacyExportCreate`)
// ============================================================================

async fn create_privacy_export(
    State(state): State<PrivacyLifecycleRoutesState>,
    uri: Uri,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let caller = match authenticate_resolved_caller(
        &state.auth,
        state.lifecycle_store.policy(),
        &headers,
        OperationKind::Export,
        state.now_epoch_ms(),
        ME_EXPORTS_PATH,
    ) {
        Ok(caller) => caller,
        Err(response) => return response,
    };

    // Fail closed with HTTP 403 for bot sessions before parsing or validating
    // request parameters, headers or JSON payloads.
    if caller.bot_attribution().is_some()
        || !matches!(caller.identity(), CallerIdentity::Human { .. })
    {
        return ProblemDetails::forbidden(ForbiddenCode::Forbidden, ME_EXPORTS_PATH)
            .into_response();
    }

    if uri.query().is_some() {
        return routes::validation(
            ME_EXPORTS_PATH,
            "$query",
            "not_allowed",
            "Query parameters are not allowed for this operation.",
        );
    }
    if !routes::is_application_json(&headers) {
        return routes::validation(
            ME_EXPORTS_PATH,
            "$body",
            "invalid_json",
            "A valid JSON request body is required.",
        );
    }

    let req: PrivacyExportWireRequest = match parse_strict_json_body(ME_EXPORTS_PATH, body) {
        Ok(req) => req,
        Err(response) => return response,
    };

    if let Some(key) = req.idempotency_key.as_deref() {
        if IdempotencyKey::parse(key).is_err() {
            return routes::validation(
                ME_EXPORTS_PATH,
                "idempotency_key",
                "invalid_format",
                "Idempotency key must contain 8 to 128 contract-safe characters.",
            );
        }
    }

    let format = match PrivacyExportFormat::parse(&req.format) {
        Ok(format) => format,
        Err(err) => return lifecycle_error_response(ME_EXPORTS_PATH, err),
    };

    let parsed_scopes: Option<Vec<MemoryScope>> = match req.scopes.as_ref() {
        Some(raw_scopes) => {
            if raw_scopes.is_empty() {
                return routes::validation(
                    ME_EXPORTS_PATH,
                    "scopes",
                    "min_items",
                    "Scopes must contain at least one memory scope.",
                );
            }
            let mut seen = HashSet::with_capacity(raw_scopes.len());
            let mut out = Vec::with_capacity(raw_scopes.len());
            for raw in raw_scopes {
                let scope = match parse_memory_scope(raw) {
                    Ok(scope) => scope,
                    Err(_) => {
                        return routes::validation(
                            ME_EXPORTS_PATH,
                            "scopes",
                            "invalid_enum",
                            "Each scope must be user_private, user_bot, room_shared or room_bot.",
                        );
                    }
                };
                if !seen.insert(scope) {
                    return routes::validation(
                        ME_EXPORTS_PATH,
                        "scopes",
                        "duplicate_items",
                        "Scopes must not contain duplicate values.",
                    );
                }
                out.push(scope);
            }
            Some(out)
        }
        None => None,
    };

    let owner_id = caller.initiating_user_id();
    let include_superseded = req.include_superseded.unwrap_or(false);
    let include_excluded = req.include_excluded.unwrap_or(false);

    let _idem_guard = match req.idempotency_key.as_deref() {
        Some(key) => acquire_idempotency_lock(&state.idempotency, owner_id.as_str(), key).await,
        None => None,
    };

    let needs_epoch_check =
        req.idempotency_key.is_some() || state.has_cached_exports_for_owner(owner_id.as_str());
    let current_revocation_epoch = if needs_epoch_check {
        match state
            .lifecycle_store
            .current_owner_revocation_epoch(owner_id)
            .await
        {
            Ok(epoch) => {
                sweep_stale_owner_exports(&state.idempotency, owner_id.as_str(), epoch);
                Some(epoch)
            }
            Err(err) => return lifecycle_error_response(ME_EXPORTS_PATH, err),
        }
    } else {
        None
    };

    let idempotency_ctx = req.idempotency_key.as_deref().map(|key| {
        let fingerprint = fingerprint_export_request(
            format,
            parsed_scopes.as_deref(),
            include_superseded,
            include_excluded,
        );
        let pre_generation = current_owner_generation(&state.idempotency, owner_id.as_str());
        (key, fingerprint, pre_generation)
    });

    if let (Some((key, fingerprint, _)), Some(epoch)) = (idempotency_ctx, current_revocation_epoch)
    {
        if let Some(cached) = check_export_idempotency(
            &state.idempotency,
            owner_id.as_str(),
            key,
            &fingerprint,
            epoch,
            ME_EXPORTS_PATH,
        ) {
            return cached;
        }
    }

    let export = match state
        .lifecycle_store
        .export_memories(
            &caller,
            ExportMemoriesRequest {
                format,
                scopes: parsed_scopes,
                include_superseded,
                include_excluded,
                now: state.now_utc_string(),
                timestamp_epoch_ms: state.now_epoch_ms(),
            },
        )
        .await
    {
        Ok(export) => export,
        Err(err) => return lifecycle_error_response(ME_EXPORTS_PATH, err),
    };

    // Re-check owner revocation epoch AND in-memory invalidation generation
    // under the cache mutex so a concurrent forget cannot be overwritten by
    // a late cache insertion.
    if let (Some((key, fingerprint, pre_generation)), Some(pre_epoch)) =
        (idempotency_ctx, current_revocation_epoch)
    {
        let post_epoch = state
            .lifecycle_store
            .current_owner_revocation_epoch(owner_id)
            .await
            .unwrap_or(u64::MAX);
        if post_epoch == pre_epoch {
            if let Ok(value) = serde_json::to_value(&export) {
                store_export_idempotency(
                    &state.idempotency,
                    owner_id.as_str(),
                    key,
                    fingerprint,
                    pre_epoch,
                    pre_generation,
                    value,
                );
            }
        } else {
            sweep_stale_owner_exports(&state.idempotency, owner_id.as_str(), post_epoch);
        }
    }

    routes::json_response(StatusCode::OK, export)
}

// ============================================================================
// Authentication, error mapping & strict JSON helpers
// ============================================================================

#[allow(clippy::result_large_err)]
fn authenticate_resolved_caller(
    auth: &AuthState,
    policy: PolicyService,
    headers: &HeaderMap,
    operation: OperationKind,
    timestamp_epoch_ms: u64,
    instance: &str,
) -> Result<ResolvedCaller, Response> {
    let session = routes::authenticated_session(auth, headers);
    let supplied = extract_client_supplied_principals(headers);
    let caller_identity = session.as_ref().and_then(session_to_caller_identity);
    let resolution = policy.resolve_caller(CallerResolutionInput {
        authenticated_session: caller_identity,
        client_supplied_principal_ids: &supplied,
        surface: ProtectedSurface::Export,
        operation,
        policy_revision: Revision::new(1).expect("revision 1"),
        timestamp_epoch_ms,
    });
    match resolution {
        Ok((caller, _audit)) => Ok(caller),
        Err(denial) => {
            if session.is_none()
                && denial.reason == terminalq_domain::policy::PolicyDenialReason::Unauthenticated
            {
                Err(routes::unauthorized(instance))
            } else {
                Err(ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response())
            }
        }
    }
}

fn session_to_caller_identity(session: &Session) -> Option<CallerIdentity> {
    let principal_id = PrincipalId::parse(session.principal.principal_id).ok()?;
    match session.principal.kind {
        "human" => {
            let principal = Principal::new(
                principal_id,
                PrincipalKind::Human,
                session.principal.display_name,
            )
            .ok()?;
            let role = match session.principal.role {
                "owner" => PrincipalRole::Owner,
                "member" => PrincipalRole::Member,
                "reader" => PrincipalRole::Reader,
                _ => return None,
            };
            CallerIdentity::authenticated_human(principal, session.session_id.clone(), role).ok()
        }
        "bot" => {
            let bot_principal = Principal::new(
                principal_id,
                PrincipalKind::Bot,
                session.principal.display_name,
            )
            .ok()?;
            let owner_id_str = session.principal.owner_principal_id?;
            let owner_id = PrincipalId::parse(owner_id_str).ok()?;
            let owner_principal =
                Principal::new(owner_id, PrincipalKind::Human, "Workspace Owner").ok()?;
            let role = match session.principal.role {
                "owner" => PrincipalRole::Owner,
                "member" => PrincipalRole::Member,
                "reader" => PrincipalRole::Reader,
                _ => return None,
            };
            let bot_id = BotId::parse(session.principal.principal_id).ok()?;
            let room_id = RoomId::parse("room_bot_session").ok()?;
            let run_id = BotRunId::parse("run_bot_session").ok()?;
            let attr = BotActionAttribution::new(
                bot_principal,
                bot_id,
                owner_principal,
                session.session_id.clone(),
                role,
                room_id,
                run_id,
            )
            .ok()?;
            Some(CallerIdentity::Bot(attr))
        }
        _ => None,
    }
}

fn lifecycle_error_response(instance: &str, error: MemoryStoreError) -> Response {
    match error {
        MemoryStoreError::Validation(err) => ProblemDetails::validation(
            instance,
            vec![ProblemFieldError::sanitized(
                err.field, err.code, err.detail,
            )],
        )
        .into_response(),
        MemoryStoreError::Unauthorized(_) => {
            ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response()
        }
        MemoryStoreError::Conflict { code, .. } => privacy_conflict_response(code, instance),
        MemoryStoreError::RoomNotFound => {
            ProblemDetails::not_found(NotFoundCode::RoomNotFound, instance).into_response()
        }
        MemoryStoreError::NotFound => {
            ProblemDetails::not_found(NotFoundCode::NotFound, instance).into_response()
        }
        MemoryStoreError::Storage(_) => ProblemDetails::unavailable(instance).into_response(),
        MemoryStoreError::CorruptData(_) => routes::internal_problem(instance),
    }
}

fn safe_lifecycle_request_instance(path: &str) -> String {
    if path == ME_EXPORTS_PATH {
        ME_EXPORTS_PATH.to_owned()
    } else {
        crate::errors::safe_known_instance(path).to_owned()
    }
}

// ============================================================================
// Idempotency helpers
// ============================================================================

async fn acquire_idempotency_lock(
    cache: &ExportIdempotencyCache,
    principal_id: &str,
    key: &str,
) -> Option<tokio::sync::OwnedMutexGuard<()>> {
    let lock = {
        let mut guard = cache.lock().ok()?;
        guard.key_lock((principal_id.to_owned(), key.to_owned()))
    };
    Some(lock.lock_owned().await)
}

fn current_owner_generation(cache: &ExportIdempotencyCache, principal_id: &str) -> u64 {
    cache
        .lock()
        .ok()
        .map_or(0, |guard| guard.owner_generation(principal_id))
}

fn sweep_stale_owner_exports(
    cache: &ExportIdempotencyCache,
    principal_id: &str,
    current_revocation_epoch: u64,
) {
    if let Ok(mut guard) = cache.lock() {
        guard.sweep_stale_owner_epochs(principal_id, current_revocation_epoch);
    }
}

fn check_export_idempotency(
    cache: &ExportIdempotencyCache,
    principal_id: &str,
    key: &str,
    fingerprint: &[u8; 32],
    current_revocation_epoch: u64,
    instance: &str,
) -> Option<Response> {
    let mut guard = cache.lock().ok()?;
    let map_key = (principal_id.to_owned(), key.to_owned());
    let entry = guard.get(&map_key)?.clone();
    if entry.fingerprint != *fingerprint {
        return Some(privacy_conflict_response(
            PrivacyConflictCode::ConflictingIdempotencyKey,
            instance,
        ));
    }
    if entry.revocation_epoch != current_revocation_epoch {
        guard.sweep_stale_owner_epochs(principal_id, current_revocation_epoch);
        return Some(privacy_conflict_response(
            PrivacyConflictCode::PolicyChanged,
            instance,
        ));
    }
    match entry.outcome {
        CachedExportOutcome::Response(body_json) => {
            Some(routes::json_response(StatusCode::OK, body_json))
        }
        CachedExportOutcome::Revoked => Some(privacy_conflict_response(
            PrivacyConflictCode::PolicyChanged,
            instance,
        )),
    }
}

fn store_export_idempotency(
    cache: &ExportIdempotencyCache,
    principal_id: &str,
    key: &str,
    fingerprint: [u8; 32],
    revocation_epoch: u64,
    expected_generation: u64,
    body_json: serde_json::Value,
) {
    if let Ok(mut guard) = cache.lock() {
        guard.insert(
            (principal_id.to_owned(), key.to_owned()),
            expected_generation,
            CachedExportEntry {
                fingerprint,
                revocation_epoch,
                outcome: CachedExportOutcome::Response(body_json),
            },
        );
    }
}

fn fingerprint_export_request(
    format: PrivacyExportFormat,
    scopes: Option<&[MemoryScope]>,
    include_superseded: bool,
    include_excluded: bool,
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"terminalq:privacy_export_create:v1\0");
    hasher.update(format.as_str().as_bytes());
    hasher.update(b"\0");
    match scopes {
        None => hasher.update([0u8]),
        Some(list) => {
            hasher.update([1u8]);
            let mut sorted: Vec<&str> = list.iter().map(|s| s.as_str()).collect();
            sorted.sort_unstable();
            for s in sorted {
                hasher.update(s.as_bytes());
                hasher.update(b",");
            }
        }
    }
    hasher.update([u8::from(include_superseded), u8::from(include_excluded)]);
    hasher.finalize().into()
}

// ============================================================================
// Strict duplicate-key JSON parser & non-null deserializers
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
    serde_json::from_slice::<T>(&bytes).map_err(|_| {
        routes::validation(
            instance,
            "$body",
            "invalid_json",
            "A valid JSON request body is required.",
        )
    })
}

fn deserialize_non_null_string<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    String::deserialize(deserializer).map(Some)
}

fn deserialize_non_null_bool<'de, D>(deserializer: D) -> Result<Option<bool>, D::Error>
where
    D: Deserializer<'de>,
{
    bool::deserialize(deserializer).map(Some)
}

fn deserialize_non_null_vec_string<'de, D>(deserializer: D) -> Result<Option<Vec<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    Vec::<String>::deserialize(deserializer).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn revocation_epoch_change_sweeps_all_cached_exports_for_owner_and_returns_409_policy_changed()
    {
        let cache: ExportIdempotencyCache =
            Arc::new(Mutex::new(BoundedExportIdempotencyMap::default()));
        let fingerprint = fingerprint_export_request(PrivacyExportFormat::Json, None, false, false);
        let generation = current_owner_generation(&cache, "prn_owner_human");

        store_export_idempotency(
            &cache,
            "prn_owner_human",
            "idem_exp_001",
            fingerprint,
            1,
            generation,
            serde_json::json!({ "export_id": "exp_test01", "items": [{ "content": "Sensitive" }] }),
        );
        store_export_idempotency(
            &cache,
            "prn_owner_human",
            "idem_exp_002",
            fingerprint,
            1,
            generation,
            serde_json::json!({ "export_id": "exp_test02", "items": [{ "content": "Sensitive 2" }] }),
        );

        // Same epoch replays cached 200.
        let hit = check_export_idempotency(
            &cache,
            "prn_owner_human",
            "idem_exp_001",
            &fingerprint,
            1,
            ME_EXPORTS_PATH,
        )
        .expect("cache hit at same epoch");
        assert_eq!(hit.status(), StatusCode::OK);

        // Epoch bumped (memory forgotten) sweeps ALL entries for the owner and fails closed with 409.
        let revoked = check_export_idempotency(
            &cache,
            "prn_owner_human",
            "idem_exp_001",
            &fingerprint,
            2,
            ME_EXPORTS_PATH,
        )
        .expect("revoked cache entry responds");
        assert_eq!(revoked.status(), StatusCode::CONFLICT);

        let guard = cache.lock().expect("lock cache");
        assert!(!guard.has_live_entries_for_owner("prn_owner_human"));
        for key in ["idem_exp_001", "idem_exp_002"] {
            let entry = guard
                .get(&("prn_owner_human".to_owned(), key.to_owned()))
                .expect("entry present");
            assert!(matches!(entry.outcome, CachedExportOutcome::Revoked));
        }
    }

    #[test]
    fn concurrent_forget_invalidation_blocks_late_export_cache_insertion() {
        let cache: ExportIdempotencyCache =
            Arc::new(Mutex::new(BoundedExportIdempotencyMap::default()));
        let fingerprint = fingerprint_export_request(PrivacyExportFormat::Json, None, false, false);
        let pre_generation = current_owner_generation(&cache, "prn_owner_human");

        // Simulate concurrent DELETE /api/v1/memories/{id} invalidating owner cache
        // before the in-flight export acquires the cache lock to insert its payload.
        cache
            .lock()
            .expect("lock cache")
            .invalidate_owner("prn_owner_human");

        store_export_idempotency(
            &cache,
            "prn_owner_human",
            "idem_exp_race_001",
            fingerprint,
            1,
            pre_generation,
            serde_json::json!({ "export_id": "exp_race01", "items": [{ "content": "Forgotten secret" }] }),
        );

        let guard = cache.lock().expect("lock cache");
        assert!(
            !guard.has_live_entries_for_owner("prn_owner_human"),
            "late export insert after concurrent forget must not retain live payload in RAM"
        );
        let entry = guard
            .get(&("prn_owner_human".to_owned(), "idem_exp_race_001".to_owned()))
            .expect("tombstone entry recorded");
        assert!(matches!(entry.outcome, CachedExportOutcome::Revoked));
        drop(guard);

        let replayed = check_export_idempotency(
            &cache,
            "prn_owner_human",
            "idem_exp_race_001",
            &fingerprint,
            1,
            ME_EXPORTS_PATH,
        )
        .expect("replayed tombstone must respond");
        assert_eq!(replayed.status(), StatusCode::CONFLICT);
    }
}
