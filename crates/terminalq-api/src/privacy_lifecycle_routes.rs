//! Authenticated `/api/v1/me/exports` and `/api/v1/me/deletions` REST routes,
//! content-free journal tombstone wiring for `DELETE /api/v1/memories/{memory_id}`,
//! and composed memory-lifecycle router (`terminalq-04-memory-services:T409`, `T410`).
//!
//! Enforces R013, R014, R015, R018 and D004/D006/D008/D009/D010:
//! - Strictly non-overlapping with `crate::memory_routes::router` and
//!   `crate::services_disclosure_routes::router` so `crate::server` mounts all
//!   PRD-4 privacy sub-routers cleanly with zero Axum route collisions.
//! - Exposes [`compose_memory_lifecycle_router`] pairing `memory_routes::router`
//!   (`GET/POST /api/v1/memories`, `PATCH/DELETE /api/v1/memories/{memory_id}`,
//!   `POST /api/v1/memories/{memory_id}/correct`, suggestions) with
//!   `POST /api/v1/me/exports` and `GET /api/v1/me/deletions`.
//! - Appends content-free integrity-chained tombstones to the independent
//!   `privacy-journal.sqlite3` (mode `0600`) whenever `DELETE /api/v1/memories/{memory_id}`
//!   succeeds, scrubs cached owner export payloads in RAM, and syncs
//!   `RevocationBus` policy epochs.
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
    AllowedOrigin, apply_no_store_headers, extract_client_supplied_principals,
    validate_request_host_and_origin,
};
use crate::routes;
use crate::services_disclosure_routes::{AuthorizedPrivacySseService, privacy_conflict_response};
use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::extract::rejection::BytesRejection;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::de::{DeserializeOwned, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::path::PathBuf;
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
use terminalq_runtime::revocation_bus::RevocationBus;
use terminalq_store::deletion_journal::{
    DeletionCoordinator, DeletionJobStatus, DeletionJournalError, DeletionTargetKind,
    ListDeletionsFilter, PrivacyJournal, list_deletions_from_pool,
};
use terminalq_store::memory_lifecycle::{
    ExportMemoriesRequest, MemoryLifecycleStore, PrivacyExportFormat,
};
use terminalq_store::memory_store::{MemoryStore, MemoryStoreError, parse_memory_scope};
use terminalq_store::service_bindings::PrivacyConflictCode;
use tokio::sync::OnceCell;

const ME_EXPORTS_PATH: &str = "/api/v1/me/exports";
const ME_DELETIONS_PATH: &str = "/api/v1/me/deletions";
const MAX_JSON_BODY_BYTES: usize = 64 * 1024;
const MAX_IDEMPOTENCY_ENTRIES: usize = 1_024;
const MAX_TRACKED_PRINCIPALS: usize = 256;
const DEFAULT_DELETIONS_LIMIT: usize = 50;
const MAX_DELETIONS_LIMIT: usize = 100;
const MAX_CURSOR_LEN: usize = 128;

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

type PrincipalExportInFlightLocks = HashMap<String, Arc<tokio::sync::Mutex<()>>>;

#[derive(Default)]
struct PrincipalExportIdempotencyBucket {
    order: VecDeque<String>,
    entries: HashMap<String, CachedExportEntry>,
}

struct BoundedExportIdempotencyMap {
    per_principal_cap: usize,
    max_tracked_principals: usize,
    principal_order: VecDeque<String>,
    principals: HashMap<String, PrincipalExportIdempotencyBucket>,
    in_flight_locks: HashMap<String, PrincipalExportInFlightLocks>,
    owner_generation_order: VecDeque<String>,
    owner_generations: HashMap<String, u64>,
}

impl Default for BoundedExportIdempotencyMap {
    fn default() -> Self {
        Self {
            per_principal_cap: MAX_IDEMPOTENCY_ENTRIES,
            max_tracked_principals: MAX_TRACKED_PRINCIPALS,
            principal_order: VecDeque::new(),
            principals: HashMap::new(),
            in_flight_locks: HashMap::new(),
            owner_generation_order: VecDeque::new(),
            owner_generations: HashMap::new(),
        }
    }
}

impl BoundedExportIdempotencyMap {
    fn principal_has_active_locks(&self, principal_id: &str) -> bool {
        self.in_flight_locks
            .get(principal_id)
            .is_some_and(|locks| locks.values().any(|lock| Arc::strong_count(lock) > 1))
    }

    fn touch_principal(&mut self, principal_id: &str) {
        if let Some(pos) = self.principal_order.iter().position(|p| p == principal_id) {
            self.principal_order.remove(pos);
        }
        self.principal_order.push_back(principal_id.to_owned());
    }

    fn evict_one_principal_if_full(&mut self, incoming_principal: &str) {
        if self.principals.contains_key(incoming_principal) {
            return;
        }
        while self.principals.len() >= self.max_tracked_principals {
            let victim_pos = self
                .principal_order
                .iter()
                .position(|p| {
                    !self.principal_has_active_locks(p)
                        && self.principals.get(p).is_none_or(|b| b.entries.is_empty())
                })
                .or_else(|| {
                    self.principal_order
                        .iter()
                        .position(|p| !self.principal_has_active_locks(p))
                })
                .or_else(|| (!self.principal_order.is_empty()).then_some(0));
            let Some(pos) = victim_pos else {
                break;
            };
            if let Some(victim) = self.principal_order.remove(pos) {
                self.principals.remove(&victim);
                if !self.principal_has_active_locks(&victim) {
                    self.in_flight_locks.remove(&victim);
                }
            }
        }
    }

    fn get(&self, key: &(String, String)) -> Option<&CachedExportEntry> {
        let bucket = self.principals.get(&key.0)?;
        bucket.entries.get(&key.1)
    }

    fn owner_generation(&self, owner_principal_id: &str) -> u64 {
        self.owner_generations
            .get(owner_principal_id)
            .copied()
            .unwrap_or(0)
    }

    fn bump_owner_generation(&mut self, owner_principal_id: &str) {
        if !self.owner_generations.contains_key(owner_principal_id) {
            while self.owner_generations.len() >= self.max_tracked_principals {
                let victim_pos = self
                    .owner_generation_order
                    .iter()
                    .position(|p| {
                        !self.principal_has_active_locks(p) && !self.principals.contains_key(p)
                    })
                    .or_else(|| {
                        self.owner_generation_order
                            .iter()
                            .position(|p| !self.principal_has_active_locks(p))
                    })
                    .or_else(|| (!self.owner_generation_order.is_empty()).then_some(0));
                let Some(pos) = victim_pos else {
                    break;
                };
                if let Some(victim) = self.owner_generation_order.remove(pos) {
                    self.owner_generations.remove(&victim);
                }
            }
            self.owner_generation_order
                .push_back(owner_principal_id.to_owned());
        } else if let Some(pos) = self
            .owner_generation_order
            .iter()
            .position(|p| p == owner_principal_id)
        {
            self.owner_generation_order.remove(pos);
            self.owner_generation_order
                .push_back(owner_principal_id.to_owned());
        }
        let generation = self
            .owner_generations
            .entry(owner_principal_id.to_owned())
            .or_insert(0);
        *generation = generation.saturating_add(1);
    }

    fn key_lock(&mut self, key: (String, String)) -> Arc<tokio::sync::Mutex<()>> {
        if self.in_flight_locks.len() >= self.max_tracked_principals
            && !self.in_flight_locks.contains_key(&key.0)
        {
            self.in_flight_locks.retain(|_, locks| {
                locks.retain(|_, lock| Arc::strong_count(lock) > 1);
                !locks.is_empty()
            });
        }
        let principal_locks = self.in_flight_locks.entry(key.0).or_default();
        let idem_key = key.1;
        if principal_locks.len() >= self.per_principal_cap
            && !principal_locks.contains_key(&idem_key)
        {
            principal_locks.retain(|_, lock| Arc::strong_count(lock) > 1);
        }
        Arc::clone(
            principal_locks
                .entry(idem_key)
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        )
    }

    fn prune_idle_lock(&mut self, principal_id: &str, idem_key: &str) {
        let remove_principal = if let Some(locks) = self.in_flight_locks.get_mut(principal_id) {
            let remove_key = locks
                .get(idem_key)
                .is_some_and(|lock| Arc::strong_count(lock) == 1);
            if remove_key {
                locks.remove(idem_key);
            }
            locks.is_empty()
        } else {
            false
        };
        if remove_principal {
            self.in_flight_locks.remove(principal_id);
        }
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
        self.evict_one_principal_if_full(&key.0);
        self.touch_principal(&key.0);
        let bucket = self.principals.entry(key.0).or_default();
        let idem_key = key.1;
        if !bucket.entries.contains_key(&idem_key) {
            while bucket.entries.len() >= self.per_principal_cap {
                let Some(oldest) = bucket.order.pop_front() else {
                    break;
                };
                bucket.entries.remove(&oldest);
            }
            bucket.order.push_back(idem_key.clone());
        }
        bucket.entries.insert(idem_key, entry);
    }

    fn has_live_entries_for_owner(&self, owner_principal_id: &str) -> bool {
        self.principals
            .get(owner_principal_id)
            .is_some_and(|bucket| {
                bucket
                    .entries
                    .values()
                    .any(|entry| matches!(entry.outcome, CachedExportOutcome::Response(_)))
            })
    }

    fn sweep_stale_owner_epochs(&mut self, owner_principal_id: &str, current_epoch: u64) {
        let mut revoked_any = false;
        if let Some(bucket) = self.principals.get_mut(owner_principal_id) {
            for entry in bucket.entries.values_mut() {
                if entry.revocation_epoch != current_epoch {
                    if !matches!(entry.outcome, CachedExportOutcome::Revoked) {
                        revoked_any = true;
                    }
                    entry.outcome = CachedExportOutcome::Revoked;
                }
            }
        }
        if revoked_any {
            self.bump_owner_generation(owner_principal_id);
        }
    }

    fn invalidate_owner(&mut self, owner_principal_id: &str) {
        self.bump_owner_generation(owner_principal_id);
        if let Some(bucket) = self.principals.get_mut(owner_principal_id) {
            for entry in bucket.entries.values_mut() {
                entry.outcome = CachedExportOutcome::Revoked;
            }
        }
    }
}

type ExportIdempotencyCache = Arc<Mutex<BoundedExportIdempotencyMap>>;

// ============================================================================
// Shared route state & routers
// ============================================================================

#[derive(Clone)]
enum PrivacyJournalSlot {
    Disabled,
    Open(PrivacyJournal),
    Lazy {
        path: PathBuf,
        cell: Arc<OnceCell<PrivacyJournal>>,
    },
}

impl PrivacyJournalSlot {
    async fn get_or_open(&self) -> Result<Option<PrivacyJournal>, DeletionJournalError> {
        match self {
            Self::Disabled => Ok(None),
            Self::Open(journal) => Ok(Some(journal.clone())),
            Self::Lazy { path, cell } => {
                let journal = cell
                    .get_or_try_init(|| async { PrivacyJournal::open(path).await })
                    .await?;
                Ok(Some(journal.clone()))
            }
        }
    }
}

/// Shared state for `/api/v1/me/exports` and `/api/v1/me/deletions`, plus
/// journal tombstoning and cache scrubbing on `DELETE /api/v1/memories/{memory_id}`.
#[derive(Clone)]
pub struct PrivacyLifecycleRoutesState {
    auth: AuthState,
    lifecycle_store: MemoryLifecycleStore,
    clock: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>,
    idempotency: ExportIdempotencyCache,
    journal: PrivacyJournalSlot,
    revocation_bus: Option<Arc<RevocationBus>>,
    sse: Option<AuthorizedPrivacySseService>,
}

impl PrivacyLifecycleRoutesState {
    pub fn new(auth: AuthState, lifecycle_store: MemoryLifecycleStore) -> Self {
        Self {
            auth,
            lifecycle_store,
            clock: Arc::new(|| DateTime::<Utc>::from(std::time::SystemTime::now())),
            idempotency: Arc::new(Mutex::new(BoundedExportIdempotencyMap::default())),
            journal: PrivacyJournalSlot::Disabled,
            revocation_bus: None,
            sse: None,
        }
    }

    /// Builds [`PrivacyLifecycleRoutesState`] directly from an existing [`MemoryStore`].
    pub fn from_memory_store(auth: AuthState, memory_store: MemoryStore) -> Self {
        Self::new(auth, MemoryLifecycleStore::new(memory_store))
    }

    /// Attaches an already-opened independent [`PrivacyJournal`] (`privacy-journal.sqlite3`).
    pub fn with_privacy_journal(mut self, journal: PrivacyJournal) -> Self {
        self.journal = PrivacyJournalSlot::Open(journal);
        self
    }

    /// Configures a lazily-opened independent [`PrivacyJournal`] at `path`
    /// (`privacy-journal.sqlite3`, mode `0600`) for synchronous router builders.
    pub fn with_privacy_journal_path(mut self, path: PathBuf) -> Self {
        self.journal = PrivacyJournalSlot::Lazy {
            path,
            cell: Arc::new(OnceCell::new()),
        };
        self
    }

    /// Attaches a [`RevocationBus`] so memory deletions also propagate policy
    /// version advances immediately (`<= 1s`).
    pub fn with_revocation_bus(mut self, revocation_bus: Arc<RevocationBus>) -> Self {
        self.revocation_bus = Some(revocation_bus);
        self
    }

    /// Attaches an [`AuthorizedPrivacySseService`] for authorized privacy event fan-out.
    pub fn with_sse(mut self, sse: AuthorizedPrivacySseService) -> Self {
        self.sse = Some(sse);
        self
    }

    /// Overrides the wall clock for deterministic export and deletion tests.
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

    pub fn sse(&self) -> Option<&AuthorizedPrivacySseService> {
        self.sse.as_ref()
    }

    async fn resolve_journal(&self) -> Result<Option<PrivacyJournal>, DeletionJournalError> {
        self.journal.get_or_open().await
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
/// `POST /api/v1/me/exports` and `GET /api/v1/me/deletions`.
///
/// Strictly non-overlapping with `crate::memory_routes::router` and
/// `crate::services_disclosure_routes::router`; safe to merge alongside both.
pub fn router(state: PrivacyLifecycleRoutesState) -> Router {
    Router::new()
        .route(ME_EXPORTS_PATH, post(create_privacy_export))
        .route(ME_DELETIONS_PATH, get(list_deletions))
        .layer(middleware::from_fn(enforce_lifecycle_request_safety))
        .with_state(state)
}

/// Composes `crate::memory_routes::router` (`/api/v1/memories*` including
/// `PATCH/DELETE /api/v1/memories/{memory_id}`, `POST /api/v1/memories/{memory_id}/correct`,
/// and suggestions) with [`router`] (`POST /api/v1/me/exports`,
/// `GET /api/v1/me/deletions`) without route collisions, automatically:
/// - failing closed if an attached `privacy-journal.sqlite3` fails integrity
///   verification before `DELETE /api/v1/memories/{memory_id}`,
/// - appending a content-free integrity-chained tombstone to
///   `privacy-journal.sqlite3` and registering derivative dependency links on
///   successful forgetting,
/// - scrubbing cached owner export payloads from RAM, and
/// - advancing the owner's `RevocationBus` policy version when attached.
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
    let forget_ctx = if *request.method() == axum::http::Method::DELETE {
        extract_memory_item_id(request.uri().path()).and_then(|memory_id| {
            routes::authenticated_session(&state.auth, request.headers())
                .filter(|session| session.principal.kind == "human")
                .map(|session| {
                    (
                        session.principal.principal_id.to_owned(),
                        memory_id,
                        safe_lifecycle_request_instance(request.uri().path()),
                    )
                })
        })
    } else {
        None
    };

    // If an independent privacy journal is configured, fail closed BEFORE
    // forgetting when the journal file has been tampered with or has insecure permissions.
    let resolved_journal = if let Some((_, _, ref instance)) = forget_ctx {
        match state.resolve_journal().await {
            Ok(Some(journal)) => {
                if journal.verify_integrity().await.is_err() {
                    let mut resp = ProblemDetails::unavailable(instance).into_response();
                    apply_no_store_headers(&mut resp);
                    return resp;
                }
                Some(journal)
            }
            Ok(None) => None,
            Err(_) => {
                let mut resp = ProblemDetails::unavailable(instance).into_response();
                apply_no_store_headers(&mut resp);
                return resp;
            }
        }
    } else {
        None
    };

    let response = next.run(request).await;
    if response.status().is_success() {
        if let Some((owner_id, decoded_memory_id, instance)) = forget_ctx {
            state.invalidate_for_owner(&owner_id);

            let (parts, body) = response.into_parts();
            let body_bytes = match to_bytes(body, MAX_JSON_BODY_BYTES).await {
                Ok(bytes) => bytes,
                Err(_) => {
                    let mut resp = ProblemDetails::unavailable(&instance).into_response();
                    apply_no_store_headers(&mut resp);
                    return resp;
                }
            };

            let parsed = serde_json::from_slice::<serde_json::Value>(&body_bytes).ok();
            let canonical_memory_id = parsed
                .as_ref()
                .and_then(|v| v.get("memory_id"))
                .and_then(|v| v.as_str())
                .unwrap_or(&decoded_memory_id);
            let deletion_id = parsed
                .as_ref()
                .and_then(|v| v.get("deletion_id"))
                .and_then(|v| v.as_str());
            let requested_at = parsed
                .as_ref()
                .and_then(|v| v.get("requested_at"))
                .and_then(|v| v.as_str())
                .unwrap_or_default();

            let (policy_version, revocation_epoch) =
                if let Ok(owner_pid) = PrincipalId::parse(&owner_id) {
                    let rev_epoch = state
                        .lifecycle_store
                        .current_owner_revocation_epoch(&owner_pid)
                        .await
                        .unwrap_or(1);
                    let pv = read_owner_policy_version_from_pool(
                        state.memory_store().pool(),
                        owner_pid.as_str(),
                    )
                    .await
                    .unwrap_or(1);
                    if let Some(ref bus) = state.revocation_bus {
                        let _ = bus.advance_policy_version(&owner_pid, pv.max(1), state.now_utc());
                    }
                    (pv.max(1), rev_epoch)
                } else {
                    (1, 0)
                };

            if let (Some(journal), Some(del_id)) = (resolved_journal, deletion_id) {
                let coordinator = DeletionCoordinator::new(
                    state.memory_store().pool().clone(),
                    journal,
                    state.memory_store().mode(),
                );
                let ts = if requested_at.is_empty() {
                    state.now_utc_string()
                } else {
                    requested_at.to_owned()
                };
                if coordinator
                    .record_memory_forget_tombstone(
                        &owner_id,
                        canonical_memory_id,
                        del_id,
                        policy_version,
                        revocation_epoch,
                        &ts,
                    )
                    .await
                    .is_err()
                {
                    let mut resp = ProblemDetails::unavailable(&instance).into_response();
                    apply_no_store_headers(&mut resp);
                    return resp;
                }
            }

            let mut rebuilt = Response::from_parts(parts, Body::from(body_bytes));
            apply_no_store_headers(&mut rebuilt);
            return rebuilt;
        }
    }
    response
}

/// Middleware mounted on `services_disclosure_routes::router` inside `server.rs`
/// so successful `POST /api/v1/me/services/{binding_id}/revoke` responses also
/// append a content-free `revocation_marker` into `privacy-journal.sqlite3`,
/// failing closed before mutation if journal resolution or integrity fails.
pub async fn record_service_revocation_on_revoke(
    State(state): State<PrivacyLifecycleRoutesState>,
    request: Request,
    next: Next,
) -> Response {
    let revoke_ctx = if *request.method() == axum::http::Method::POST {
        extract_service_revoke_binding_id(request.uri().path()).and_then(|binding_id| {
            routes::authenticated_session(&state.auth, request.headers())
                .filter(|session| session.principal.kind == "human")
                .map(|session| {
                    (
                        session.principal.principal_id.to_owned(),
                        binding_id,
                        safe_lifecycle_request_instance(request.uri().path()),
                    )
                })
        })
    } else {
        None
    };

    // Fail closed BEFORE mutating service bindings if an attached privacy
    // journal cannot be opened or fails permission/hash-chain verification.
    let resolved_journal = if let Some((_, _, ref instance)) = revoke_ctx {
        match state.resolve_journal().await {
            Ok(Some(journal)) => {
                if journal.verify_integrity().await.is_err() {
                    let mut resp = ProblemDetails::unavailable(instance).into_response();
                    apply_no_store_headers(&mut resp);
                    return resp;
                }
                Some(journal)
            }
            Ok(None) => None,
            Err(_) => {
                let mut resp = ProblemDetails::unavailable(instance).into_response();
                apply_no_store_headers(&mut resp);
                return resp;
            }
        }
    } else {
        None
    };

    let response = next.run(request).await;
    if response.status().is_success() {
        if let Some((owner_id, decoded_binding_id, instance)) = revoke_ctx {
            if let Some(journal) = resolved_journal {
                let (parts, body) = response.into_parts();
                let Ok(body_bytes) = to_bytes(body, MAX_JSON_BODY_BYTES).await else {
                    let mut resp = ProblemDetails::unavailable(&instance).into_response();
                    apply_no_store_headers(&mut resp);
                    return resp;
                };
                let parsed = serde_json::from_slice::<serde_json::Value>(&body_bytes).ok();
                let canonical_binding_id = parsed
                    .as_ref()
                    .and_then(|v| v.get("binding"))
                    .and_then(|b| b.get("binding_id"))
                    .and_then(|v| v.as_str())
                    .unwrap_or(&decoded_binding_id);
                let policy_version = parsed
                    .as_ref()
                    .and_then(|v| v.get("policy_version"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(1);
                let revocation_epoch = parsed
                    .as_ref()
                    .and_then(|v| v.get("revocation_epoch"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                let revoked_at = parsed
                    .as_ref()
                    .and_then(|v| v.get("revoked_at"))
                    .and_then(|v| v.as_str())
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| state.now_utc_string());

                let coordinator = DeletionCoordinator::new(
                    state.memory_store().pool().clone(),
                    journal,
                    state.memory_store().mode(),
                );
                if coordinator
                    .record_service_revocation(
                        &owner_id,
                        canonical_binding_id,
                        policy_version.max(1),
                        revocation_epoch,
                        &revoked_at,
                    )
                    .await
                    .is_err()
                {
                    let mut resp = ProblemDetails::unavailable(&instance).into_response();
                    apply_no_store_headers(&mut resp);
                    return resp;
                }
                let mut rebuilt = Response::from_parts(parts, Body::from(body_bytes));
                apply_no_store_headers(&mut rebuilt);
                return rebuilt;
            }
        }
    }
    response
}

fn extract_memory_item_id(path: &str) -> Option<String> {
    let raw = path
        .strip_prefix("/api/v1/memories/")
        .filter(|rest| !rest.is_empty() && !rest.contains('/'))?;
    let decoded = percent_decode_path_segment(raw)?;
    (!decoded.is_empty() && !decoded.contains('/')).then_some(decoded)
}

fn extract_service_revoke_binding_id(path: &str) -> Option<String> {
    let raw = path
        .strip_prefix("/api/v1/me/services/")
        .and_then(|rest| rest.strip_suffix("/revoke"))
        .filter(|id| !id.is_empty() && !id.contains('/'))?;
    let decoded = percent_decode_path_segment(raw)?;
    (!decoded.is_empty() && !decoded.contains('/')).then_some(decoded)
}

fn percent_decode_path_segment(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = (bytes[i + 1] as char).to_digit(16)?;
            let lo = (bytes[i + 2] as char).to_digit(16)?;
            out.push(((hi << 4) | lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

async fn read_owner_policy_version_from_pool(
    pool: &sqlx::SqlitePool,
    owner_principal_id: &str,
) -> Result<u64, sqlx::Error> {
    let val: Option<i64> = sqlx::query_scalar(
        "SELECT policy_version FROM privacy_policy_epochs WHERE owner_principal_id = ?",
    )
    .bind(owner_principal_id)
    .fetch_optional(pool)
    .await?;
    Ok(val.and_then(|v| u64::try_from(v).ok()).unwrap_or(1))
}

async fn enforce_lifecycle_request_safety(request: Request, next: Next) -> Response {
    let instance = safe_lifecycle_request_instance(request.uri().path());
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
// GET /api/v1/me/deletions (`deletionsList`)
// ============================================================================

async fn list_deletions(
    State(state): State<PrivacyLifecycleRoutesState>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let caller = match authenticate_resolved_caller_on_surface(
        &state.auth,
        state.lifecycle_store.policy(),
        &headers,
        ProtectedSurface::Memory,
        OperationKind::Read,
        state.now_epoch_ms(),
        ME_DELETIONS_PATH,
    ) {
        Ok(caller) => caller,
        Err(response) => return response,
    };

    // Fail closed with HTTP 403 for bot sessions before parsing query params.
    if caller.bot_attribution().is_some()
        || !matches!(caller.identity(), CallerIdentity::Human { .. })
    {
        return ProblemDetails::forbidden(ForbiddenCode::Forbidden, ME_DELETIONS_PATH)
            .into_response();
    }

    let params = match parse_deletions_query_params(uri.query(), ME_DELETIONS_PATH) {
        Ok(params) => params,
        Err(response) => return response,
    };

    let status = match params.get("status").map(String::as_str) {
        Some(raw) => match DeletionJobStatus::parse(raw) {
            Ok(s) => Some(s),
            Err(err) => return deletion_error_response(ME_DELETIONS_PATH, err),
        },
        None => None,
    };
    let target_kind = match params.get("target_kind").map(String::as_str) {
        Some(raw) => match DeletionTargetKind::parse(raw) {
            Ok(k) => Some(k),
            Err(err) => return deletion_error_response(ME_DELETIONS_PATH, err),
        },
        None => None,
    };
    let limit = match params.get("limit").map(String::as_str) {
        Some(raw) => match raw.parse::<usize>() {
            Ok(n) if (1..=MAX_DELETIONS_LIMIT).contains(&n) => Some(n),
            _ => {
                return routes::validation(
                    ME_DELETIONS_PATH,
                    "limit",
                    "out_of_range",
                    "Limit must be an integer between 1 and 100.",
                );
            }
        },
        None => Some(DEFAULT_DELETIONS_LIMIT),
    };
    let cursor = match params.get("cursor").map(String::as_str) {
        Some(raw) => {
            if raw.is_empty()
                || raw.len() > MAX_CURSOR_LEN
                || !raw.bytes().all(|b| {
                    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'=' | b'-')
                })
            {
                return routes::validation(
                    ME_DELETIONS_PATH,
                    "cursor",
                    "invalid_format",
                    "Cursor format is invalid.",
                );
            }
            Some(raw.to_owned())
        }
        None => None,
    };

    match list_deletions_from_pool(
        state.memory_store().pool(),
        state.memory_store().mode(),
        &caller,
        ListDeletionsFilter {
            status,
            target_kind,
            limit,
            cursor,
        },
        state.now_epoch_ms(),
    )
    .await
    {
        Ok(list) => routes::json_response(StatusCode::OK, list),
        Err(err) => deletion_error_response(ME_DELETIONS_PATH, err),
    }
}

#[allow(clippy::result_large_err)]
fn parse_deletions_query_params(
    raw_query: Option<&str>,
    instance: &str,
) -> Result<HashMap<String, String>, Response> {
    const ALLOWED: &[&str] = &["status", "target_kind", "limit", "cursor"];
    let mut map = HashMap::new();
    let Some(query) = raw_query else {
        return Ok(map);
    };
    if query.is_empty() {
        return Ok(map);
    }
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (key_raw, val_raw) = pair.split_once('=').unwrap_or((pair, ""));
        let key = percent_decode(key_raw).ok_or_else(|| {
            routes::validation(
                instance,
                "$query",
                "invalid_query",
                "Query parameter encoding is invalid.",
            )
        })?;
        let val = percent_decode(val_raw).ok_or_else(|| {
            routes::validation(
                instance,
                "$query",
                "invalid_query",
                "Query parameter encoding is invalid.",
            )
        })?;
        if !ALLOWED.contains(&key.as_str()) {
            return Err(routes::validation(
                instance,
                "$query",
                "unknown_parameter",
                "Query parameter is not allowed for this operation.",
            ));
        }
        if map.insert(key, val).is_some() {
            return Err(routes::validation(
                instance,
                "$query",
                "duplicate_parameter",
                "Duplicate query parameters are not allowed.",
            ));
        }
    }
    Ok(map)
}

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' => {
                if i + 2 >= bytes.len() {
                    return None;
                }
                let hi = (bytes[i + 1] as char).to_digit(16)?;
                let lo = (bytes[i + 2] as char).to_digit(16)?;
                out.push(((hi << 4) | lo) as u8);
                i += 3;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

fn deletion_error_response(instance: &str, error: DeletionJournalError) -> Response {
    match error {
        DeletionJournalError::Validation(err) => ProblemDetails::validation(
            instance,
            vec![ProblemFieldError::sanitized(
                err.field, err.code, err.detail,
            )],
        )
        .into_response(),
        DeletionJournalError::Unauthorized(_) => {
            ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response()
        }
        DeletionJournalError::Conflict { code, .. } => privacy_conflict_response(code, instance),
        DeletionJournalError::NotFound => {
            ProblemDetails::not_found(NotFoundCode::NotFound, instance).into_response()
        }
        DeletionJournalError::IntegrityViolation(_)
        | DeletionJournalError::InsecurePermissions(_)
        | DeletionJournalError::Storage(_)
        | DeletionJournalError::Io(_) => ProblemDetails::unavailable(instance).into_response(),
        DeletionJournalError::MemoryStore(err) => lifecycle_error_response(instance, err),
        DeletionJournalError::TombstonedResurrectionBlocked { .. }
        | DeletionJournalError::RevokedGrantResurrectionBlocked { .. } => {
            privacy_conflict_response(PrivacyConflictCode::PolicyChanged, instance)
        }
        DeletionJournalError::PurgeSurfaceFailed { .. } | DeletionJournalError::CorruptData(_) => {
            routes::internal_problem(instance)
        }
    }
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
    authenticate_resolved_caller_on_surface(
        auth,
        policy,
        headers,
        ProtectedSurface::Export,
        operation,
        timestamp_epoch_ms,
        instance,
    )
}

#[allow(clippy::result_large_err)]
fn authenticate_resolved_caller_on_surface(
    auth: &AuthState,
    policy: PolicyService,
    headers: &HeaderMap,
    surface: ProtectedSurface,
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
        surface,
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
    let principal_id = PrincipalId::parse(session.principal.principal_id.as_str()).ok()?;
    match session.principal.kind {
        "human" => {
            let principal = Principal::new(
                principal_id,
                PrincipalKind::Human,
                session.principal.display_name.as_str(),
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
                session.principal.display_name.as_str(),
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
            let bot_id = BotId::parse(session.principal.principal_id.as_str()).ok()?;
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
    } else if path == ME_DELETIONS_PATH {
        ME_DELETIONS_PATH.to_owned()
    } else if extract_memory_item_id(path).is_some() {
        "/api/v1/memories/_".to_owned()
    } else if extract_service_revoke_binding_id(path).is_some() {
        "/api/v1/me/services/_/revoke".to_owned()
    } else {
        crate::errors::safe_known_instance(path).to_owned()
    }
}

// ============================================================================
// Idempotency helpers
// ============================================================================

struct ExportIdempotencyLockGuard {
    guard: Option<tokio::sync::OwnedMutexGuard<()>>,
    cache: ExportIdempotencyCache,
    principal_id: String,
    idem_key: String,
}

impl Drop for ExportIdempotencyLockGuard {
    fn drop(&mut self) {
        self.guard.take();
        if let Ok(mut map) = self.cache.lock() {
            map.prune_idle_lock(&self.principal_id, &self.idem_key);
        }
    }
}

async fn acquire_idempotency_lock(
    cache: &ExportIdempotencyCache,
    principal_id: &str,
    key: &str,
) -> Option<ExportIdempotencyLockGuard> {
    let lock = {
        let mut guard = cache.lock().ok()?;
        guard.key_lock((principal_id.to_owned(), key.to_owned()))
    };
    let owned = lock.lock_owned().await;
    Some(ExportIdempotencyLockGuard {
        guard: Some(owned),
        cache: Arc::clone(cache),
        principal_id: principal_id.to_owned(),
        idem_key: key.to_owned(),
    })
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

    #[tokio::test]
    async fn export_idempotency_bounds_principals_generations_and_prunes_idle_locks() {
        let cache: ExportIdempotencyCache =
            Arc::new(Mutex::new(BoundedExportIdempotencyMap::default()));
        let fingerprint = fingerprint_export_request(PrivacyExportFormat::Json, None, false, false);
        for i in 0..(MAX_TRACKED_PRINCIPALS + 10) {
            let pid = format!("prn_exp_scale_{i:04}");
            let key = format!("idem_exp_{i:04}");
            {
                let _lock = acquire_idempotency_lock(&cache, &pid, &key)
                    .await
                    .expect("acquire export lock");
                let owner_gen = current_owner_generation(&cache, &pid);
                store_export_idempotency(
                    &cache,
                    &pid,
                    &key,
                    fingerprint,
                    1,
                    owner_gen,
                    serde_json::json!({ "export_id": format!("exp_{i:04}") }),
                );
            }
            cache.lock().expect("lock cache").invalidate_owner(&pid);
        }
        let guard = cache.lock().expect("lock cache");
        assert!(guard.principals.len() <= MAX_TRACKED_PRINCIPALS);
        assert!(guard.owner_generations.len() <= MAX_TRACKED_PRINCIPALS);
        assert_eq!(guard.in_flight_locks.len(), 0);
    }
}
