//! Authenticated `/api/v1/memories*`, `/api/v1/memories/suggestions*` REST
//! routes and visibility-safe citation projections for Contributions, Evidence
//! Items and Brief snapshots (`terminalq-04-memory-services:T408`).
//!
//! Enforces R009, R010, R011, R012, R018 and D002/D009:
//! - Strict `cookieAuth`, loopback `Host`/`Origin`, `Cache-Control: no-store`,
//!   `X-Content-Type-Options: nosniff`, and strict duplicate-key JSON rejection
//!   returning HTTP `400 ValidationProblem` (never `422`).
//! - Optimistic-concurrency conflicts and idempotency-key mismatches return
//!   HTTP `409 PrivacyConflictProblem`.
//! - Bots attempting to create confirmed memories, upgrade `inferred` items to
//!   `confirmed`, promote private scopes to shared rooms, or accept/dismiss
//!   suggestions fail closed with HTTP `403`.
//! - Restricted readers requesting memory search, citations or Brief snapshots
//!   referencing private or removed memories receive opaque `restricted` or
//!   `deleted` references without private labels, subjects, owners or excerpts.

#![forbid(unsafe_code)]

use crate::auth::{AuthState, Session};
use crate::errors::{ForbiddenCode, NotFoundCode, ProblemDetails, ProblemFieldError};
use crate::policy_guard::{
    AllowedOrigin, apply_no_store_headers, extract_client_supplied_principals,
    validate_request_host_and_origin,
};
use crate::routes;
use crate::services_disclosure_routes::{AuthorizedPrivacySseService, privacy_conflict_response};
use axum::Router;
use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, PathRejection};
use axum::extract::{Path, Request, State};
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
use std::sync::{Arc, Mutex};
use terminalq_domain::bot::BotId;
use terminalq_domain::bot_run::BotRunId;
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::ids::{IdempotencyKey, Revision};
use terminalq_domain::policy::{
    BotActionAttribution, CallerIdentity, CallerResolutionInput, OperationKind, PolicyService,
    PrincipalRole, ProtectedSurface, ResolvedCaller,
};
use terminalq_domain::room::{ResourceId, RoomId};
use terminalq_store::memory_store::{
    CorrectMemoryRequest, CreateMemoryRequest, DELETED_CITATION_LABEL, DELETED_CITATION_REASON,
    DecideSuggestionRequest, ForgetMemoryRequest, ListMemoriesFilter, ListSuggestionsFilter,
    MemoryCitationWire, MemoryStore, MemoryStoreError, MemorySuggestionDecisionKind,
    UpdateMemoryRequest, parse_memory_capture_method, parse_memory_confirmation_status,
    parse_memory_scope, parse_memory_visibility, parse_suggestion_status,
};
use terminalq_store::service_bindings::PrivacyConflictCode;

const MEMORIES_PATH: &str = "/api/v1/memories";
const MEMORY_ITEM_PATH: &str = "/api/v1/memories/{memory_id}";
const MEMORY_CORRECT_PATH: &str = "/api/v1/memories/{memory_id}/correct";
const MEMORY_SUGGESTIONS_PATH: &str = "/api/v1/memories/suggestions";
const MEMORY_SUGGESTION_DECIDE_PATH: &str = "/api/v1/memories/suggestions/{suggestion_id}/decide";

const FALLBACK_MEMORIES_INSTANCE: &str = "/api/v1/memories";
const FALLBACK_SUGGESTIONS_INSTANCE: &str = "/api/v1/memories/suggestions";

const MAX_JSON_BODY_BYTES: usize = 64 * 1024;
const MAX_IDENTIFIER_LEN: usize = 128;
const MAX_CORRECTION_REASON_CHARS: usize = 240;
const DEFAULT_LIST_LIMIT: usize = 50;
const MAX_LIST_LIMIT: usize = 100;
const MAX_IDEMPOTENCY_ENTRIES: usize = 1_024;
const MAX_TRACKED_PRINCIPALS: usize = 256;

// ============================================================================
// Shared route state & router
// ============================================================================

#[derive(Clone)]
enum CachedIdempotencyOutcome {
    Response {
        status: StatusCode,
        body_json: serde_json::Value,
    },
    Forgotten,
}

#[derive(Clone)]
struct CachedIdempotencyEntry {
    fingerprint: [u8; 32],
    referenced_memory_ids: Vec<String>,
    outcome: CachedIdempotencyOutcome,
}

type MemoryOpKey = (String, String);
type PrincipalMemoryInFlightLocks = HashMap<MemoryOpKey, Arc<tokio::sync::Mutex<()>>>;

#[derive(Default)]
struct PrincipalMemoryIdempotencyBucket {
    order: VecDeque<MemoryOpKey>,
    entries: HashMap<MemoryOpKey, CachedIdempotencyEntry>,
}

struct BoundedIdempotencyMap {
    per_principal_cap: usize,
    max_tracked_principals: usize,
    principal_order: VecDeque<String>,
    principals: HashMap<String, PrincipalMemoryIdempotencyBucket>,
    in_flight_locks: HashMap<String, PrincipalMemoryInFlightLocks>,
    forgotten_order: VecDeque<String>,
    forgotten_memories: HashSet<String>,
}

impl Default for BoundedIdempotencyMap {
    fn default() -> Self {
        Self {
            per_principal_cap: MAX_IDEMPOTENCY_ENTRIES,
            max_tracked_principals: MAX_TRACKED_PRINCIPALS,
            principal_order: VecDeque::new(),
            principals: HashMap::new(),
            in_flight_locks: HashMap::new(),
            forgotten_order: VecDeque::new(),
            forgotten_memories: HashSet::new(),
        }
    }
}

impl BoundedIdempotencyMap {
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

    fn get(&self, key: &(String, String, String)) -> Option<&CachedIdempotencyEntry> {
        let bucket = self.principals.get(&key.0)?;
        bucket.entries.get(&(key.1.clone(), key.2.clone()))
    }

    fn key_lock(&mut self, key: (String, String, String)) -> Arc<tokio::sync::Mutex<()>> {
        if self.in_flight_locks.len() >= self.max_tracked_principals
            && !self.in_flight_locks.contains_key(&key.0)
        {
            self.in_flight_locks.retain(|_, locks| {
                locks.retain(|_, lock| Arc::strong_count(lock) > 1);
                !locks.is_empty()
            });
        }
        let principal_locks = self.in_flight_locks.entry(key.0).or_default();
        let op_key = (key.1, key.2);
        if principal_locks.len() >= self.per_principal_cap && !principal_locks.contains_key(&op_key)
        {
            principal_locks.retain(|_, lock| Arc::strong_count(lock) > 1);
        }
        Arc::clone(
            principal_locks
                .entry(op_key)
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        )
    }

    fn prune_idle_lock(&mut self, principal_id: &str, op_key: &MemoryOpKey) {
        let remove_principal = if let Some(locks) = self.in_flight_locks.get_mut(principal_id) {
            let remove_op = locks
                .get(op_key)
                .is_some_and(|lock| Arc::strong_count(lock) == 1);
            if remove_op {
                locks.remove(op_key);
            }
            locks.is_empty()
        } else {
            false
        };
        if remove_principal {
            self.in_flight_locks.remove(principal_id);
        }
    }

    fn insert(&mut self, key: (String, String, String), mut entry: CachedIdempotencyEntry) {
        if entry
            .referenced_memory_ids
            .iter()
            .any(|id| self.forgotten_memories.contains(id))
        {
            entry.outcome = CachedIdempotencyOutcome::Forgotten;
        }
        self.evict_one_principal_if_full(&key.0);
        self.touch_principal(&key.0);
        let bucket = self.principals.entry(key.0).or_default();
        let op_key = (key.1, key.2);
        if !bucket.entries.contains_key(&op_key) {
            while bucket.entries.len() >= self.per_principal_cap {
                let Some(oldest) = bucket.order.pop_front() else {
                    break;
                };
                bucket.entries.remove(&oldest);
            }
            bucket.order.push_back(op_key.clone());
        }
        bucket.entries.insert(op_key, entry);
    }

    /// Records `memory_id` as forgotten and scrubs all cached response bodies
    /// referencing it immediately, replacing them with a content-free tombstone
    /// so neither prior nor concurrently racing mutations can cache or replay
    /// forgotten memory content.
    fn invalidate_memory(&mut self, memory_id: &str) {
        if self.forgotten_memories.insert(memory_id.to_owned()) {
            if self.forgotten_order.len() >= MAX_IDEMPOTENCY_ENTRIES {
                if let Some(oldest) = self.forgotten_order.pop_front() {
                    self.forgotten_memories.remove(&oldest);
                }
            }
            self.forgotten_order.push_back(memory_id.to_owned());
        }
        for bucket in self.principals.values_mut() {
            for entry in bucket.entries.values_mut() {
                if entry.referenced_memory_ids.iter().any(|id| id == memory_id) {
                    entry.outcome = CachedIdempotencyOutcome::Forgotten;
                }
            }
        }
    }
}

type MemoryIdempotencyCache = Arc<Mutex<BoundedIdempotencyMap>>;

/// Shared state for `/api/v1/memories*` and `/api/v1/memories/suggestions*`.
#[derive(Clone)]
pub struct MemoryRoutesState {
    auth: AuthState,
    memory_store: MemoryStore,
    sse: Option<AuthorizedPrivacySseService>,
    clock: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>,
    idempotency: MemoryIdempotencyCache,
}

impl MemoryRoutesState {
    pub fn new(auth: AuthState, memory_store: MemoryStore) -> Self {
        Self {
            auth,
            memory_store,
            sse: None,
            clock: Arc::new(|| DateTime::<Utc>::from(std::time::SystemTime::now())),
            idempotency: Arc::new(Mutex::new(BoundedIdempotencyMap::default())),
        }
    }

    /// Overrides the wall clock for deterministic expiry and citation tests.
    pub fn with_clock(mut self, clock: impl Fn() -> DateTime<Utc> + Send + Sync + 'static) -> Self {
        self.clock = Arc::new(clock);
        self
    }

    /// Attaches an [`AuthorizedPrivacySseService`] so committed room-scoped
    /// `memory.updated` events fan out immediately to authorized subscribers.
    pub fn with_sse(mut self, sse: AuthorizedPrivacySseService) -> Self {
        self.sse = Some(sse);
        self
    }

    pub fn auth(&self) -> &AuthState {
        &self.auth
    }

    pub fn memory_store(&self) -> &MemoryStore {
        &self.memory_store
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
/// `/api/v1/memories*` and `/api/v1/memories/suggestions*`.
pub fn router(state: MemoryRoutesState) -> Router {
    Router::new()
        .route(MEMORIES_PATH, get(list_memories).post(create_memory))
        .route(MEMORY_SUGGESTIONS_PATH, get(list_suggestions))
        .route(MEMORY_SUGGESTION_DECIDE_PATH, post(decide_suggestion))
        .route(
            MEMORY_ITEM_PATH,
            get(get_memory).patch(update_memory).delete(forget_memory),
        )
        .route(MEMORY_CORRECT_PATH, post(correct_memory))
        .layer(middleware::from_fn(enforce_memory_request_safety))
        .with_state(state)
}

async fn enforce_memory_request_safety(request: Request, next: Next) -> Response {
    let instance = safe_memory_request_instance(request.uri().path());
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
// Visibility-safe citation projection helpers for Briefs, Contributions & Evidence
// ============================================================================

/// Projects a single memory reference into a visibility-safe
/// [`MemoryCitationWire`] for `reader`.
pub async fn project_memory_citation_wire(
    store: &MemoryStore,
    reader: &ResolvedCaller,
    memory_id: &str,
    citation_id: &str,
    now: &str,
    timestamp_epoch_ms: u64,
) -> Result<MemoryCitationWire, MemoryStoreError> {
    store
        .project_citation(reader, memory_id, citation_id, now, timestamp_epoch_ms)
        .await
}

/// Attaches a visibility-safe `memory_citation` (plus `visibility` and optional
/// `redacted_reason`) onto an OpenAPI `EvidenceItem` JSON object.
///
/// When `reader` is restricted or the memory has been forgotten/deleted,
/// private `label`, `title`, `summary` and `excerpt` fields on the evidence
/// item are replaced with opaque neutral references so private labels,
/// subjects and excerpts never leak and removed contents are never reconstructed.
pub async fn project_evidence_item_citation(
    store: &MemoryStore,
    reader: &ResolvedCaller,
    evidence_item: &mut serde_json::Value,
    memory_id: &str,
    citation_id: &str,
    now: &str,
    timestamp_epoch_ms: u64,
) -> Result<MemoryCitationWire, MemoryStoreError> {
    let citation = store
        .project_citation(reader, memory_id, citation_id, now, timestamp_epoch_ms)
        .await?;
    apply_citation_projection_to_evidence_object(evidence_item, &citation);
    Ok(citation)
}

/// Attaches visibility-safe `memory_citations` onto an OpenAPI `Contribution`
/// JSON object.
pub async fn project_contribution_citations(
    store: &MemoryStore,
    reader: &ResolvedCaller,
    contribution: &mut serde_json::Value,
    refs: &[(String, String)],
    now: &str,
    timestamp_epoch_ms: u64,
) -> Result<Vec<MemoryCitationWire>, MemoryStoreError> {
    let citations = store
        .project_citations_batch(reader, refs, now, timestamp_epoch_ms)
        .await?;
    if let Some(obj) = contribution.as_object_mut() {
        obj.insert(
            "memory_citations".to_owned(),
            serde_json::to_value(&citations).unwrap_or_else(|_| serde_json::json!([])),
        );
    }
    Ok(citations)
}

/// Recursively re-projects all `memory_citation` and `memory_citations` entries
/// inside a Brief or room snapshot JSON payload against `reader`'s current
/// authorization state.
///
/// Restricted readers and post-deletion readers receive opaque `restricted` or
/// `deleted` references with zero private labels, subjects, owners or excerpts.
pub async fn project_brief_snapshot_citations(
    store: &MemoryStore,
    reader: &ResolvedCaller,
    snapshot: &mut serde_json::Value,
    now: &str,
    timestamp_epoch_ms: u64,
) -> Result<(), MemoryStoreError> {
    project_snapshot_node(store, reader, snapshot, now, timestamp_epoch_ms).await
}

fn project_snapshot_node<'a>(
    store: &'a MemoryStore,
    reader: &'a ResolvedCaller,
    node: &'a mut serde_json::Value,
    now: &'a str,
    timestamp_epoch_ms: u64,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), MemoryStoreError>> + Send + 'a>>
{
    Box::pin(async move {
        match node {
            serde_json::Value::Object(map) => {
                // Handle single `memory_citation` object (e.g. on EvidenceItem).
                let single_ref = map.get("memory_citation").and_then(extract_citation_ref);
                if let Some((citation_id, memory_id)) = single_ref {
                    let projected = project_citation_or_deleted(
                        store,
                        reader,
                        &memory_id,
                        &citation_id,
                        now,
                        timestamp_epoch_ms,
                    )
                    .await?;
                    apply_citation_projection_to_evidence_map(map, &projected);
                }

                // Handle `memory_citations` array (e.g. on Contribution or Brief).
                let multi_refs =
                    map.get("memory_citations")
                        .and_then(|v| v.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(extract_citation_ref)
                                .collect::<Vec<_>>()
                        });
                if let Some(refs) = multi_refs {
                    let mut projected_list = Vec::with_capacity(refs.len());
                    for (citation_id, memory_id) in refs {
                        let projected = project_citation_or_deleted(
                            store,
                            reader,
                            &memory_id,
                            &citation_id,
                            now,
                            timestamp_epoch_ms,
                        )
                        .await?;
                        projected_list.push(projected);
                    }
                    map.insert(
                        "memory_citations".to_owned(),
                        serde_json::to_value(&projected_list)
                            .unwrap_or_else(|_| serde_json::json!([])),
                    );
                }

                // Recurse into nested objects/arrays (excluding already-projected citation keys).
                let keys: Vec<String> = map
                    .keys()
                    .filter(|k| k.as_str() != "memory_citation" && k.as_str() != "memory_citations")
                    .cloned()
                    .collect();
                for key in keys {
                    if let Some(child) = map.get_mut(&key) {
                        project_snapshot_node(store, reader, child, now, timestamp_epoch_ms)
                            .await?;
                    }
                }
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    project_snapshot_node(store, reader, item, now, timestamp_epoch_ms).await?;
                }
            }
            _ => {}
        }
        Ok(())
    })
}

async fn project_citation_or_deleted(
    store: &MemoryStore,
    reader: &ResolvedCaller,
    memory_id: &str,
    citation_id: &str,
    now: &str,
    timestamp_epoch_ms: u64,
) -> Result<MemoryCitationWire, MemoryStoreError> {
    match store
        .project_citation(reader, memory_id, citation_id, now, timestamp_epoch_ms)
        .await
    {
        Ok(citation) => Ok(citation),
        Err(MemoryStoreError::Validation(_)) => Ok(MemoryCitationWire {
            citation_id: citation_id.to_owned(),
            memory_id: memory_id.to_owned(),
            visibility: "deleted".to_owned(),
            version: 1,
            scope: None,
            owner_principal_id: None,
            subject: None,
            excerpt: None,
            origin_evidence_ref: None,
            confirmation_status: None,
            display_label: DELETED_CITATION_LABEL.to_owned(),
            redacted_reason: Some(DELETED_CITATION_REASON.to_owned()),
            recorded_at: None,
            recalled_at: now.to_owned(),
        }),
        Err(err) => Err(err),
    }
}

fn extract_citation_ref(val: &serde_json::Value) -> Option<(String, String)> {
    let obj = val.as_object()?;
    let memory_id = obj.get("memory_id")?.as_str()?.to_owned();
    let citation_id = obj
        .get("citation_id")
        .and_then(|v| v.as_str())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("cit_{memory_id}"));
    Some((citation_id, memory_id))
}

fn apply_citation_projection_to_evidence_object(
    evidence_item: &mut serde_json::Value,
    citation: &MemoryCitationWire,
) {
    if let Some(map) = evidence_item.as_object_mut() {
        apply_citation_projection_to_evidence_map(map, citation);
    }
}

fn apply_citation_projection_to_evidence_map(
    map: &mut serde_json::Map<String, serde_json::Value>,
    citation: &MemoryCitationWire,
) {
    let is_opaque = matches!(citation.visibility.as_str(), "restricted" | "deleted");
    map.insert(
        "visibility".to_owned(),
        serde_json::Value::String(citation.visibility.clone()),
    );
    map.insert(
        "memory_citation".to_owned(),
        serde_json::to_value(citation).unwrap_or(serde_json::Value::Null),
    );
    if let Some(ref reason) = citation.redacted_reason {
        map.insert(
            "redacted_reason".to_owned(),
            serde_json::Value::String(reason.clone()),
        );
    } else {
        map.remove("redacted_reason");
    }

    if is_opaque {
        for field in ["label", "title"] {
            if map.contains_key(field) {
                map.insert(
                    field.to_owned(),
                    serde_json::Value::String(citation.display_label.clone()),
                );
            }
        }
        for field in ["summary", "excerpt", "subject", "content"] {
            if map.contains_key(field) {
                map.insert(
                    field.to_owned(),
                    serde_json::Value::String(
                        citation
                            .redacted_reason
                            .clone()
                            .unwrap_or_else(|| citation.display_label.clone()),
                    ),
                );
            }
        }
    }
}

// ============================================================================
// Wire request DTOs matching contracts/openapi.yaml (closed, deny_unknown_fields)
// ============================================================================

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct MemoryCreateWireRequest {
    subject: String,
    content: String,
    scope: String,
    #[serde(default)]
    room_id: Option<String>,
    #[serde(default)]
    bot_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_string")]
    visibility: Option<String>,
    #[serde(default)]
    origin_evidence_ref: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_string")]
    capture_method: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_f64")]
    confidence: Option<f64>,
    #[serde(default)]
    expires_at: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_string")]
    idempotency_key: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct MemoryUpdateWireRequest {
    expected_revision: u64,
    #[serde(default, deserialize_with = "deserialize_non_null_bool")]
    excluded_from_recall: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_optional_nullable_string")]
    expires_at: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_non_null_string")]
    scope: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional_nullable_string")]
    room_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_optional_nullable_string")]
    bot_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_non_null_string")]
    visibility: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_string")]
    confirmation_status: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_string")]
    idempotency_key: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct MemoryCorrectWireRequest {
    expected_revision: u64,
    #[serde(default, deserialize_with = "deserialize_non_null_string")]
    corrected_subject: Option<String>,
    corrected_content: String,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    expires_at: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_string")]
    idempotency_key: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct MemorySuggestionDecisionWireRequest {
    decision: String,
    expected_revision: u64,
    #[serde(default, deserialize_with = "deserialize_non_null_string")]
    override_scope: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_string")]
    override_subject: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_string")]
    override_content: Option<String>,
    #[serde(default)]
    expires_at: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_string")]
    idempotency_key: Option<String>,
}

// ============================================================================
// HTTP handlers
// ============================================================================

async fn list_memories(
    State(state): State<MemoryRoutesState>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let caller = match authenticate_resolved_caller(
        &state.auth,
        state.memory_store.policy(),
        &headers,
        OperationKind::Read,
        state.now_epoch_ms(),
        MEMORIES_PATH,
    ) {
        Ok(caller) => caller,
        Err(response) => return response,
    };

    let params = match parse_query_params(
        uri.query(),
        &[
            "scope",
            "room_id",
            "bot_id",
            "confirmation_status",
            "include_excluded",
            "include_superseded",
            "q",
            "limit",
            "cursor",
        ],
        MEMORIES_PATH,
    ) {
        Ok(params) => params,
        Err(response) => return response,
    };

    let scope = match params.get("scope").map(String::as_str) {
        Some(raw) => match parse_memory_scope(raw) {
            Ok(s) => Some(s),
            Err(err) => return memory_error_response(MEMORIES_PATH, err),
        },
        None => None,
    };
    let room_id = match params.get("room_id").map(String::as_str) {
        Some(raw) => match parse_room_id_value(raw, "room_id", MEMORIES_PATH) {
            Ok(id) => Some(id),
            Err(resp) => return resp,
        },
        None => None,
    };
    let bot_id = match params.get("bot_id").map(String::as_str) {
        Some(raw) => match parse_bot_id_value(raw, "bot_id", MEMORIES_PATH) {
            Ok(id) => Some(id),
            Err(resp) => return resp,
        },
        None => None,
    };
    let confirmation_status = match params.get("confirmation_status").map(String::as_str) {
        Some(raw) => match parse_memory_confirmation_status(raw) {
            Ok(s) => Some(s),
            Err(err) => return memory_error_response(MEMORIES_PATH, err),
        },
        None => None,
    };
    let include_excluded = match parse_bool_param(
        params.get("include_excluded").map(String::as_str),
        "include_excluded",
        MEMORIES_PATH,
    ) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let include_superseded = match parse_bool_param(
        params.get("include_superseded").map(String::as_str),
        "include_superseded",
        MEMORIES_PATH,
    ) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let limit = match parse_limit_param(params.get("limit").map(String::as_str), MEMORIES_PATH) {
        Ok(n) => n,
        Err(resp) => return resp,
    };
    let cursor = match params.get("cursor").map(String::as_str) {
        Some(raw) => match validate_cursor_format(raw, MEMORIES_PATH) {
            Ok(()) => Some(raw.to_owned()),
            Err(resp) => return resp,
        },
        None => None,
    };

    let query = params.get("q").cloned();

    match state
        .memory_store
        .list_memories(
            &caller,
            ListMemoriesFilter {
                scope,
                room_id,
                bot_id,
                confirmation_status,
                include_excluded,
                include_superseded,
                query,
                limit: Some(limit),
                cursor,
                now: state.now_utc_string(),
                timestamp_epoch_ms: state.now_epoch_ms(),
            },
        )
        .await
    {
        Ok(list) => routes::json_response(StatusCode::OK, list),
        Err(err) => memory_error_response(MEMORIES_PATH, err),
    }
}

async fn create_memory(
    State(state): State<MemoryRoutesState>,
    uri: Uri,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let caller = match authenticate_resolved_caller(
        &state.auth,
        state.memory_store.policy(),
        &headers,
        OperationKind::Write,
        state.now_epoch_ms(),
        MEMORIES_PATH,
    ) {
        Ok(caller) => caller,
        Err(response) => return response,
    };
    if uri.query().is_some() {
        return routes::validation(
            MEMORIES_PATH,
            "$query",
            "not_allowed",
            "Query parameters are not allowed for this operation.",
        );
    }
    if !routes::is_application_json(&headers) {
        return routes::validation(
            MEMORIES_PATH,
            "$body",
            "invalid_json",
            "A valid JSON request body is required.",
        );
    }
    let req: MemoryCreateWireRequest = match parse_strict_json_body(MEMORIES_PATH, body) {
        Ok(req) => req,
        Err(response) => return response,
    };

    if let Some(key) = req.idempotency_key.as_deref() {
        if IdempotencyKey::parse(key).is_err() {
            return routes::validation(
                MEMORIES_PATH,
                "idempotency_key",
                "invalid_format",
                "Idempotency key must contain 8 to 128 contract-safe characters.",
            );
        }
    }

    let scope = match parse_memory_scope(&req.scope) {
        Ok(s) => s,
        Err(err) => return memory_error_response(MEMORIES_PATH, err),
    };
    let room_id = match req.room_id.as_deref() {
        Some(raw) => match parse_room_id_value(raw, "room_id", MEMORIES_PATH) {
            Ok(id) => Some(id),
            Err(resp) => return resp,
        },
        None => None,
    };
    let bot_id = match req.bot_id.as_deref() {
        Some(raw) => match parse_bot_id_value(raw, "bot_id", MEMORIES_PATH) {
            Ok(id) => Some(id),
            Err(resp) => return resp,
        },
        None => None,
    };
    let visibility = match req.visibility.as_deref() {
        Some(raw) => match parse_memory_visibility(raw) {
            Ok(v) => Some(v),
            Err(err) => return memory_error_response(MEMORIES_PATH, err),
        },
        None => None,
    };
    let origin_evidence_ref = match req.origin_evidence_ref.as_deref() {
        Some(raw) => {
            if !is_prefixed_identifier(raw) {
                return routes::validation(
                    MEMORIES_PATH,
                    "origin_evidence_ref",
                    "invalid_identifier",
                    "Origin evidence reference identifier is invalid.",
                );
            }
            match ResourceId::parse(raw) {
                Ok(id) => Some(id),
                Err(_) => {
                    return routes::validation(
                        MEMORIES_PATH,
                        "origin_evidence_ref",
                        "invalid_identifier",
                        "Origin evidence reference identifier is invalid.",
                    );
                }
            }
        }
        None => None,
    };
    let capture_method = match req.capture_method.as_deref() {
        Some(raw) => match parse_memory_capture_method(raw) {
            Ok(m) => Some(m),
            Err(err) => return memory_error_response(MEMORIES_PATH, err),
        },
        None => None,
    };

    if caller.bot_attribution().is_some() {
        return ProblemDetails::forbidden(ForbiddenCode::Forbidden, MEMORIES_PATH).into_response();
    }

    let actor_key = caller.initiating_user_id().as_str();
    let fingerprint = fingerprint_memory_create(&req);
    let _idem_guard = match req.idempotency_key.as_deref() {
        Some(key) => {
            acquire_idempotency_lock(&state.idempotency, actor_key, "memory_create", key).await
        }
        None => None,
    };
    if let Some(key) = req.idempotency_key.as_deref() {
        if let Some(cached) = check_idempotency(
            &state.idempotency,
            actor_key,
            "memory_create",
            key,
            &fingerprint,
            MEMORIES_PATH,
        ) {
            return cached;
        }
    }

    let outcome = match state
        .memory_store
        .create_memory(
            &caller,
            CreateMemoryRequest {
                memory_id: None,
                subject: req.subject,
                content: req.content,
                scope,
                room_id,
                bot_id,
                visibility,
                origin_evidence_ref,
                capture_method,
                confidence: req.confidence,
                expires_at: req.expires_at,
                allow_bot_inferred_opt_in: false,
                now: state.now_utc_string(),
                timestamp_epoch_ms: state.now_epoch_ms(),
            },
        )
        .await
    {
        Ok(outcome) => outcome,
        Err(err) => return memory_error_response(MEMORIES_PATH, err),
    };

    if let (Some(sse), Some(event)) = (state.sse.as_ref(), outcome.event.as_ref()) {
        sse.publish_authorized(event);
    }

    if let Some(key) = req.idempotency_key.as_deref() {
        if let Ok(value) = serde_json::to_value(&outcome.memory) {
            store_idempotency(
                &state.idempotency,
                actor_key,
                "memory_create",
                key,
                fingerprint,
                vec![outcome.memory.memory_id.clone()],
                StatusCode::CREATED,
                value,
            );
        }
    }

    routes::json_response(StatusCode::CREATED, outcome.memory)
}

async fn get_memory(
    State(state): State<MemoryRoutesState>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let (memory_id, instance) = match parse_prefixed_path(
        path,
        "memory_id",
        "/api/v1/memories/",
        None,
        "/api/v1/memories/_",
    ) {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };
    let caller = match authenticate_resolved_caller(
        &state.auth,
        state.memory_store.policy(),
        &headers,
        OperationKind::Read,
        state.now_epoch_ms(),
        &instance,
    ) {
        Ok(caller) => caller,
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

    match state
        .memory_store
        .get_memory(
            &caller,
            &memory_id,
            &state.now_utc_string(),
            state.now_epoch_ms(),
        )
        .await
    {
        Ok(item) => routes::json_response(StatusCode::OK, item),
        Err(err) => memory_error_response(&instance, err),
    }
}

async fn update_memory(
    State(state): State<MemoryRoutesState>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let (memory_id, instance) = match parse_prefixed_path(
        path,
        "memory_id",
        "/api/v1/memories/",
        None,
        "/api/v1/memories/_",
    ) {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };
    let caller = match authenticate_resolved_caller(
        &state.auth,
        state.memory_store.policy(),
        &headers,
        OperationKind::Write,
        state.now_epoch_ms(),
        &instance,
    ) {
        Ok(caller) => caller,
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
    let req: MemoryUpdateWireRequest = match parse_strict_json_body(&instance, body) {
        Ok(req) => req,
        Err(response) => return response,
    };

    if let Some(key) = req.idempotency_key.as_deref() {
        if IdempotencyKey::parse(key).is_err() {
            return routes::validation(
                &instance,
                "idempotency_key",
                "invalid_format",
                "Idempotency key must contain 8 to 128 contract-safe characters.",
            );
        }
    }

    let expected_revision = match Revision::new(req.expected_revision) {
        Ok(rev) if rev.get() >= 1 => rev,
        _ => {
            return routes::validation(
                &instance,
                "expected_revision",
                "out_of_range",
                "Expected revision must be at least 1.",
            );
        }
    };

    let scope = match req.scope.as_deref() {
        Some(raw) => match parse_memory_scope(raw) {
            Ok(s) => Some(s),
            Err(err) => return memory_error_response(&instance, err),
        },
        None => None,
    };
    let room_id = match req.room_id.as_ref() {
        Some(Some(raw)) => match parse_room_id_value(raw, "room_id", &instance) {
            Ok(id) => Some(Some(id)),
            Err(resp) => return resp,
        },
        Some(None) => Some(None),
        None => None,
    };
    let bot_id = match req.bot_id.as_ref() {
        Some(Some(raw)) => match parse_bot_id_value(raw, "bot_id", &instance) {
            Ok(id) => Some(Some(id)),
            Err(resp) => return resp,
        },
        Some(None) => Some(None),
        None => None,
    };
    let visibility = match req.visibility.as_deref() {
        Some(raw) => match parse_memory_visibility(raw) {
            Ok(v) => Some(v),
            Err(err) => return memory_error_response(&instance, err),
        },
        None => None,
    };
    let confirmation_status = match req.confirmation_status.as_deref() {
        Some(raw) => match parse_memory_confirmation_status(raw) {
            Ok(c) => Some(c),
            Err(err) => return memory_error_response(&instance, err),
        },
        None => None,
    };

    if caller.bot_attribution().is_some() {
        return ProblemDetails::forbidden(ForbiddenCode::Forbidden, &instance).into_response();
    }

    let actor_key = caller.initiating_user_id().as_str();
    let fingerprint = fingerprint_memory_update(&memory_id, &req);
    let _idem_guard = match req.idempotency_key.as_deref() {
        Some(key) => {
            acquire_idempotency_lock(&state.idempotency, actor_key, "memory_update", key).await
        }
        None => None,
    };
    if let Some(key) = req.idempotency_key.as_deref() {
        if let Some(cached) = check_idempotency(
            &state.idempotency,
            actor_key,
            "memory_update",
            key,
            &fingerprint,
            &instance,
        ) {
            return cached;
        }
    }

    let outcome = match state
        .memory_store
        .update_memory(
            &caller,
            &memory_id,
            UpdateMemoryRequest {
                expected_revision,
                excluded_from_recall: req.excluded_from_recall,
                expires_at: req.expires_at,
                scope,
                room_id,
                bot_id,
                visibility,
                confirmation_status,
                now: state.now_utc_string(),
                timestamp_epoch_ms: state.now_epoch_ms(),
            },
        )
        .await
    {
        Ok(outcome) => outcome,
        Err(err) => return memory_error_response(&instance, err),
    };

    if let (Some(sse), Some(event)) = (state.sse.as_ref(), outcome.event.as_ref()) {
        sse.publish_authorized(event);
    }

    if let Some(key) = req.idempotency_key.as_deref() {
        if let Ok(value) = serde_json::to_value(&outcome.memory) {
            store_idempotency(
                &state.idempotency,
                actor_key,
                "memory_update",
                key,
                fingerprint,
                vec![outcome.memory.memory_id.clone()],
                StatusCode::OK,
                value,
            );
        }
    }

    routes::json_response(StatusCode::OK, outcome.memory)
}

async fn correct_memory(
    State(state): State<MemoryRoutesState>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let (memory_id, instance) = match parse_prefixed_path(
        path,
        "memory_id",
        "/api/v1/memories/",
        Some("correct"),
        "/api/v1/memories/_/correct",
    ) {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };
    let caller = match authenticate_resolved_caller(
        &state.auth,
        state.memory_store.policy(),
        &headers,
        OperationKind::Write,
        state.now_epoch_ms(),
        &instance,
    ) {
        Ok(caller) => caller,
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
    let req: MemoryCorrectWireRequest = match parse_strict_json_body(&instance, body) {
        Ok(req) => req,
        Err(response) => return response,
    };

    if let Some(key) = req.idempotency_key.as_deref() {
        if IdempotencyKey::parse(key).is_err() {
            return routes::validation(
                &instance,
                "idempotency_key",
                "invalid_format",
                "Idempotency key must contain 8 to 128 contract-safe characters.",
            );
        }
    }
    if let Some(reason) = req.reason.as_deref() {
        if reason.chars().count() > MAX_CORRECTION_REASON_CHARS || reason.contains('\0') {
            return routes::validation(
                &instance,
                "reason",
                "invalid_length",
                "Correction reason must be at most 240 characters.",
            );
        }
    }

    let expected_revision = match Revision::new(req.expected_revision) {
        Ok(rev) if rev.get() >= 1 => rev,
        _ => {
            return routes::validation(
                &instance,
                "expected_revision",
                "out_of_range",
                "Expected revision must be at least 1.",
            );
        }
    };

    if caller.bot_attribution().is_some() {
        return ProblemDetails::forbidden(ForbiddenCode::Forbidden, &instance).into_response();
    }

    let actor_key = caller.initiating_user_id().as_str();
    let fingerprint = fingerprint_memory_correct(&memory_id, &req);
    let _idem_guard = match req.idempotency_key.as_deref() {
        Some(key) => {
            acquire_idempotency_lock(&state.idempotency, actor_key, "memory_correct", key).await
        }
        None => None,
    };
    if let Some(key) = req.idempotency_key.as_deref() {
        if let Some(cached) = check_idempotency(
            &state.idempotency,
            actor_key,
            "memory_correct",
            key,
            &fingerprint,
            &instance,
        ) {
            return cached;
        }
    }

    let outcome = match state
        .memory_store
        .correct_memory(
            &caller,
            &memory_id,
            CorrectMemoryRequest {
                new_memory_id: None,
                expected_revision,
                corrected_subject: req.corrected_subject,
                corrected_content: req.corrected_content,
                origin_evidence_ref: None,
                expires_at: req.expires_at,
                now: state.now_utc_string(),
                timestamp_epoch_ms: state.now_epoch_ms(),
            },
        )
        .await
    {
        Ok(outcome) => outcome,
        Err(err) => return memory_error_response(&instance, err),
    };

    if let Some(sse) = state.sse.as_ref() {
        for event in &outcome.events {
            sse.publish_authorized(event);
        }
    }

    if let Some(key) = req.idempotency_key.as_deref() {
        if let Ok(value) = serde_json::to_value(&outcome.result) {
            store_idempotency(
                &state.idempotency,
                actor_key,
                "memory_correct",
                key,
                fingerprint,
                vec![
                    outcome.result.superseded_memory.memory_id.clone(),
                    outcome.result.current_memory.memory_id.clone(),
                ],
                StatusCode::CREATED,
                value,
            );
        }
    }

    routes::json_response(StatusCode::CREATED, outcome.result)
}

async fn forget_memory(
    State(state): State<MemoryRoutesState>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let (memory_id, instance) = match parse_prefixed_path(
        path,
        "memory_id",
        "/api/v1/memories/",
        None,
        "/api/v1/memories/_",
    ) {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };
    let caller = match authenticate_resolved_caller(
        &state.auth,
        state.memory_store.policy(),
        &headers,
        OperationKind::Delete,
        state.now_epoch_ms(),
        &instance,
    ) {
        Ok(caller) => caller,
        Err(response) => return response,
    };

    let params = match parse_query_params(uri.query(), &["expected_revision"], &instance) {
        Ok(params) => params,
        Err(response) => return response,
    };
    let expected_revision = match params.get("expected_revision").map(String::as_str) {
        Some(raw) => match raw.parse::<u64>().ok().and_then(|v| Revision::new(v).ok()) {
            Some(rev) if rev.get() >= 1 => Some(rev),
            _ => {
                return routes::validation(
                    &instance,
                    "expected_revision",
                    "out_of_range",
                    "Expected revision must be an integer >= 1.",
                );
            }
        },
        None => None,
    };

    let outcome = match state
        .memory_store
        .forget_memory(
            &caller,
            &memory_id,
            ForgetMemoryRequest {
                expected_revision,
                now: state.now_utc_string(),
                timestamp_epoch_ms: state.now_epoch_ms(),
            },
        )
        .await
    {
        Ok(outcome) => outcome,
        Err(err) => return memory_error_response(&instance, err),
    };

    // Immediately scrub any cached idempotency responses referencing this memory
    // so replaying an older idempotency key can never leak or resurrect content.
    invalidate_idempotency_for_memory(&state.idempotency, &memory_id);

    if let (Some(sse), Some(event)) = (state.sse.as_ref(), outcome.event.as_ref()) {
        sse.publish_authorized(event);
    }

    routes::json_response(StatusCode::OK, outcome.result)
}

async fn list_suggestions(
    State(state): State<MemoryRoutesState>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let caller = match authenticate_resolved_caller(
        &state.auth,
        state.memory_store.policy(),
        &headers,
        OperationKind::Read,
        state.now_epoch_ms(),
        MEMORY_SUGGESTIONS_PATH,
    ) {
        Ok(caller) => caller,
        Err(response) => return response,
    };

    let params = match parse_query_params(
        uri.query(),
        &["status", "room_id", "bot_id", "limit", "cursor"],
        MEMORY_SUGGESTIONS_PATH,
    ) {
        Ok(params) => params,
        Err(response) => return response,
    };

    let status = match params.get("status").map(String::as_str) {
        Some(raw) => match parse_suggestion_status(raw) {
            Ok(s) => Some(s),
            Err(err) => return memory_error_response(MEMORY_SUGGESTIONS_PATH, err),
        },
        None => None,
    };
    let room_id = match params.get("room_id").map(String::as_str) {
        Some(raw) => match parse_room_id_value(raw, "room_id", MEMORY_SUGGESTIONS_PATH) {
            Ok(id) => Some(id),
            Err(resp) => return resp,
        },
        None => None,
    };
    let bot_id = match params.get("bot_id").map(String::as_str) {
        Some(raw) => match parse_bot_id_value(raw, "bot_id", MEMORY_SUGGESTIONS_PATH) {
            Ok(id) => Some(id),
            Err(resp) => return resp,
        },
        None => None,
    };
    let limit = match parse_limit_param(
        params.get("limit").map(String::as_str),
        MEMORY_SUGGESTIONS_PATH,
    ) {
        Ok(n) => n,
        Err(resp) => return resp,
    };
    let cursor = match params.get("cursor").map(String::as_str) {
        Some(raw) => match validate_cursor_format(raw, MEMORY_SUGGESTIONS_PATH) {
            Ok(()) => Some(raw.to_owned()),
            Err(resp) => return resp,
        },
        None => None,
    };

    match state
        .memory_store
        .list_suggestions(
            &caller,
            ListSuggestionsFilter {
                status,
                room_id,
                bot_id,
                limit: Some(limit),
                cursor,
                now: state.now_utc_string(),
                timestamp_epoch_ms: state.now_epoch_ms(),
            },
        )
        .await
    {
        Ok(list) => routes::json_response(StatusCode::OK, list),
        Err(err) => memory_error_response(MEMORY_SUGGESTIONS_PATH, err),
    }
}

async fn decide_suggestion(
    State(state): State<MemoryRoutesState>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let (suggestion_id, instance) = match parse_prefixed_path(
        path,
        "suggestion_id",
        "/api/v1/memories/suggestions/",
        Some("decide"),
        "/api/v1/memories/suggestions/_/decide",
    ) {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };
    let caller = match authenticate_resolved_caller(
        &state.auth,
        state.memory_store.policy(),
        &headers,
        OperationKind::Write,
        state.now_epoch_ms(),
        &instance,
    ) {
        Ok(caller) => caller,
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
    let req: MemorySuggestionDecisionWireRequest = match parse_strict_json_body(&instance, body) {
        Ok(req) => req,
        Err(response) => return response,
    };

    if let Some(key) = req.idempotency_key.as_deref() {
        if IdempotencyKey::parse(key).is_err() {
            return routes::validation(
                &instance,
                "idempotency_key",
                "invalid_format",
                "Idempotency key must contain 8 to 128 contract-safe characters.",
            );
        }
    }

    let decision = match MemorySuggestionDecisionKind::parse(&req.decision) {
        Ok(d) => d,
        Err(err) => return memory_error_response(&instance, err),
    };
    let expected_revision = match Revision::new(req.expected_revision) {
        Ok(rev) if rev.get() >= 1 => rev,
        _ => {
            return routes::validation(
                &instance,
                "expected_revision",
                "out_of_range",
                "Expected revision must be at least 1.",
            );
        }
    };
    let override_scope = match req.override_scope.as_deref() {
        Some(raw) => match parse_memory_scope(raw) {
            Ok(s) => Some(s),
            Err(err) => return memory_error_response(&instance, err),
        },
        None => None,
    };

    if caller.bot_attribution().is_some() {
        return ProblemDetails::forbidden(ForbiddenCode::Forbidden, &instance).into_response();
    }

    let actor_key = caller.initiating_user_id().as_str();
    let fingerprint = fingerprint_suggestion_decide(&suggestion_id, &req);
    let _idem_guard = match req.idempotency_key.as_deref() {
        Some(key) => {
            acquire_idempotency_lock(
                &state.idempotency,
                actor_key,
                "memory_suggestion_decide",
                key,
            )
            .await
        }
        None => None,
    };
    if let Some(key) = req.idempotency_key.as_deref() {
        if let Some(cached) = check_idempotency(
            &state.idempotency,
            actor_key,
            "memory_suggestion_decide",
            key,
            &fingerprint,
            &instance,
        ) {
            return cached;
        }
    }

    let outcome = match state
        .memory_store
        .decide_suggestion(
            &caller,
            &suggestion_id,
            DecideSuggestionRequest {
                decision,
                expected_revision,
                override_scope,
                override_subject: req.override_subject,
                override_content: req.override_content,
                expires_at: req.expires_at,
                now: state.now_utc_string(),
                timestamp_epoch_ms: state.now_epoch_ms(),
            },
        )
        .await
    {
        Ok(outcome) => outcome,
        Err(err) => return memory_error_response(&instance, err),
    };

    if let (Some(sse), Some(event)) = (state.sse.as_ref(), outcome.event.as_ref()) {
        sse.publish_authorized(event);
    }

    if let Some(key) = req.idempotency_key.as_deref() {
        if let Ok(value) = serde_json::to_value(&outcome.result) {
            let referenced_ids = outcome
                .result
                .created_memory
                .as_ref()
                .map(|m| vec![m.memory_id.clone()])
                .unwrap_or_default();
            store_idempotency(
                &state.idempotency,
                actor_key,
                "memory_suggestion_decide",
                key,
                fingerprint,
                referenced_ids,
                StatusCode::OK,
                value,
            );
        }
    }

    routes::json_response(StatusCode::OK, outcome.result)
}

// ============================================================================
// Authentication, error mapping, query & strict JSON helpers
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
        surface: ProtectedSurface::Rest,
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

fn memory_error_response(instance: &str, error: MemoryStoreError) -> Response {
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

#[allow(clippy::result_large_err)]
fn parse_prefixed_path(
    path: Result<Path<String>, PathRejection>,
    field: &'static str,
    prefix: &str,
    suffix: Option<&str>,
    fallback: &str,
) -> Result<(String, String), Response> {
    let raw = match path {
        Ok(Path(val)) => val,
        Err(_) => {
            return Err(routes::validation(
                fallback,
                field,
                "invalid_identifier",
                "Identifier is invalid.",
            ));
        }
    };
    if !is_prefixed_identifier(&raw) {
        return Err(routes::validation(
            fallback,
            field,
            "invalid_identifier",
            "Identifier is invalid.",
        ));
    }
    let instance = match suffix {
        Some(sub) => format!("{prefix}{raw}/{sub}"),
        None => format!("{prefix}{raw}"),
    };
    Ok((raw, instance))
}

#[allow(clippy::result_large_err)]
fn parse_room_id_value(raw: &str, field: &'static str, instance: &str) -> Result<RoomId, Response> {
    if !is_prefixed_identifier(raw) {
        return Err(routes::validation(
            instance,
            field,
            "invalid_identifier",
            "Room identifier is invalid.",
        ));
    }
    RoomId::parse(raw).map_err(|_| {
        routes::validation(
            instance,
            field,
            "invalid_identifier",
            "Room identifier is invalid.",
        )
    })
}

#[allow(clippy::result_large_err)]
fn parse_bot_id_value(raw: &str, field: &'static str, instance: &str) -> Result<BotId, Response> {
    if !is_prefixed_identifier(raw) {
        return Err(routes::validation(
            instance,
            field,
            "invalid_identifier",
            "Bot identifier is invalid.",
        ));
    }
    BotId::parse(raw).map_err(|_| {
        routes::validation(
            instance,
            field,
            "invalid_identifier",
            "Bot identifier is invalid.",
        )
    })
}

fn safe_memory_request_instance(path: &str) -> String {
    if path == MEMORIES_PATH {
        return MEMORIES_PATH.to_owned();
    }
    if path == MEMORY_SUGGESTIONS_PATH {
        return MEMORY_SUGGESTIONS_PATH.to_owned();
    }
    if let Some(rest) = path.strip_prefix("/api/v1/memories/suggestions/") {
        let mut parts = rest.split('/');
        let first = parts.next().unwrap_or("");
        let second = parts.next();
        if parts.next().is_none() && is_prefixed_identifier(first) && second == Some("decide") {
            return format!("/api/v1/memories/suggestions/{first}/decide");
        }
        return FALLBACK_SUGGESTIONS_INSTANCE.to_owned();
    }
    if let Some(rest) = path.strip_prefix("/api/v1/memories/") {
        let mut parts = rest.split('/');
        let first = parts.next().unwrap_or("");
        let second = parts.next();
        if parts.next().is_none() && is_prefixed_identifier(first) {
            return match second {
                None => format!("/api/v1/memories/{first}"),
                Some("correct") => format!("/api/v1/memories/{first}/correct"),
                _ => FALLBACK_MEMORIES_INSTANCE.to_owned(),
            };
        }
    }
    FALLBACK_MEMORIES_INSTANCE.to_owned()
}

#[allow(clippy::result_large_err)]
fn parse_query_params(
    query: Option<&str>,
    allowed: &[&str],
    instance: &str,
) -> Result<HashMap<String, String>, Response> {
    let mut map = HashMap::new();
    let Some(query) = query else {
        return Ok(map);
    };
    if query.is_empty() {
        return Ok(map);
    }
    for pair in query.split('&') {
        let Some((raw_k, raw_v)) = pair.split_once('=') else {
            return Err(routes::validation(
                instance,
                "$query",
                "invalid_query",
                "Query parameters must be key=value pairs.",
            ));
        };
        if !allowed.contains(&raw_k) {
            return Err(routes::validation(
                instance,
                "$query",
                "unknown_parameter",
                "Unknown query parameter is not allowed.",
            ));
        }
        if map.contains_key(raw_k) {
            return Err(routes::validation(
                instance,
                "$query",
                "duplicate_parameter",
                "Duplicate query parameters are not allowed.",
            ));
        }
        let decoded_v = percent_decode_query(raw_v).ok_or_else(|| {
            routes::validation(
                instance,
                "$query",
                "invalid_query",
                "Query parameter value encoding is invalid.",
            )
        })?;
        map.insert(raw_k.to_owned(), decoded_v);
    }
    Ok(map)
}

fn percent_decode_query(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                if i + 2 >= bytes.len() {
                    return None;
                }
                let hi = from_hex_digit(bytes[i + 1])?;
                let lo = from_hex_digit(bytes[i + 2])?;
                out.push((hi << 4) | lo);
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

fn from_hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[allow(clippy::result_large_err)]
fn parse_bool_param(
    raw: Option<&str>,
    field: &'static str,
    instance: &str,
) -> Result<bool, Response> {
    match raw {
        None => Ok(false),
        Some("true") => Ok(true),
        Some("false") => Ok(false),
        Some(_) => Err(routes::validation(
            instance,
            field,
            "invalid_boolean",
            "Boolean query parameter must be true or false.",
        )),
    }
}

#[allow(clippy::result_large_err)]
fn parse_limit_param(raw: Option<&str>, instance: &str) -> Result<usize, Response> {
    let Some(raw) = raw else {
        return Ok(DEFAULT_LIST_LIMIT);
    };
    let parsed = raw.parse::<usize>().map_err(|_| {
        routes::validation(
            instance,
            "limit",
            "out_of_range",
            "Limit must be an integer between 1 and 100.",
        )
    })?;
    if !(1..=MAX_LIST_LIMIT).contains(&parsed) {
        return Err(routes::validation(
            instance,
            "limit",
            "out_of_range",
            "Limit must be an integer between 1 and 100.",
        ));
    }
    Ok(parsed)
}

#[allow(clippy::result_large_err)]
fn validate_cursor_format(raw: &str, instance: &str) -> Result<(), Response> {
    if raw.is_empty()
        || raw.len() > MAX_IDENTIFIER_LEN
        || !raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'=' | b'-'))
    {
        return Err(routes::validation(
            instance,
            "cursor",
            "invalid_cursor",
            "Cursor format is invalid.",
        ));
    }
    Ok(())
}

fn is_prefixed_identifier(value: &str) -> bool {
    let bytes = value.as_bytes();
    let Some(underscore) = value.find('_') else {
        return false;
    };
    let valid_len = (3..=MAX_IDENTIFIER_LEN).contains(&bytes.len());
    let valid_prefix = underscore >= 1
        && bytes[0].is_ascii_lowercase()
        && bytes[1..underscore]
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    let suffix = &bytes[underscore + 1..];
    let valid_suffix = !suffix.is_empty()
        && (suffix[0].is_ascii_lowercase() || suffix[0].is_ascii_digit())
        && suffix.iter().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-')
        });
    valid_len && valid_prefix && valid_suffix
}

// ============================================================================
// Idempotency helpers
// ============================================================================

struct MemoryIdempotencyLockGuard {
    guard: Option<tokio::sync::OwnedMutexGuard<()>>,
    cache: MemoryIdempotencyCache,
    principal_id: String,
    op_key: MemoryOpKey,
}

impl Drop for MemoryIdempotencyLockGuard {
    fn drop(&mut self) {
        self.guard.take();
        if let Ok(mut map) = self.cache.lock() {
            map.prune_idle_lock(&self.principal_id, &self.op_key);
        }
    }
}

async fn acquire_idempotency_lock(
    cache: &MemoryIdempotencyCache,
    principal_id: &str,
    operation: &str,
    key: &str,
) -> Option<MemoryIdempotencyLockGuard> {
    let lock = {
        let mut guard = cache.lock().ok()?;
        guard.key_lock((
            principal_id.to_owned(),
            operation.to_owned(),
            key.to_owned(),
        ))
    };
    let owned = lock.lock_owned().await;
    Some(MemoryIdempotencyLockGuard {
        guard: Some(owned),
        cache: Arc::clone(cache),
        principal_id: principal_id.to_owned(),
        op_key: (operation.to_owned(), key.to_owned()),
    })
}

fn check_idempotency(
    cache: &MemoryIdempotencyCache,
    principal_id: &str,
    operation: &str,
    key: &str,
    fingerprint: &[u8; 32],
    instance: &str,
) -> Option<Response> {
    let guard = cache.lock().ok()?;
    let entry = guard.get(&(
        principal_id.to_owned(),
        operation.to_owned(),
        key.to_owned(),
    ))?;
    if entry.fingerprint != *fingerprint {
        return Some(privacy_conflict_response(
            PrivacyConflictCode::ConflictingIdempotencyKey,
            instance,
        ));
    }
    match &entry.outcome {
        CachedIdempotencyOutcome::Response { status, body_json } => {
            Some(routes::json_response(*status, body_json.clone()))
        }
        CachedIdempotencyOutcome::Forgotten => {
            Some(ProblemDetails::not_found(NotFoundCode::NotFound, instance).into_response())
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn store_idempotency(
    cache: &MemoryIdempotencyCache,
    principal_id: &str,
    operation: &str,
    key: &str,
    fingerprint: [u8; 32],
    referenced_memory_ids: Vec<String>,
    status: StatusCode,
    body_json: serde_json::Value,
) {
    if let Ok(mut guard) = cache.lock() {
        guard.insert(
            (
                principal_id.to_owned(),
                operation.to_owned(),
                key.to_owned(),
            ),
            CachedIdempotencyEntry {
                fingerprint,
                referenced_memory_ids,
                outcome: CachedIdempotencyOutcome::Response { status, body_json },
            },
        );
    }
}

fn invalidate_idempotency_for_memory(cache: &MemoryIdempotencyCache, memory_id: &str) {
    if let Ok(mut guard) = cache.lock() {
        guard.invalidate_memory(memory_id);
    }
}

fn hash_len_prefixed_bytes(hasher: &mut Sha256, bytes: &[u8]) {
    let len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    hasher.update(len.to_be_bytes());
    hasher.update(bytes);
}

fn hash_opt_str(hasher: &mut Sha256, value: Option<&str>) {
    match value {
        None => hasher.update([0u8]),
        Some(s) => {
            hasher.update([1u8]);
            hash_len_prefixed_bytes(hasher, s.as_bytes());
        }
    }
}

fn hash_opt_nullable_str(hasher: &mut Sha256, value: Option<&Option<String>>) {
    match value {
        None => hasher.update([0u8]),
        Some(None) => hasher.update([1u8]),
        Some(Some(s)) => {
            hasher.update([2u8]);
            hash_len_prefixed_bytes(hasher, s.as_bytes());
        }
    }
}

fn fingerprint_memory_create(req: &MemoryCreateWireRequest) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"terminalq:memory_create:v1\0");
    hash_len_prefixed_bytes(&mut hasher, req.subject.as_bytes());
    hash_len_prefixed_bytes(&mut hasher, req.content.as_bytes());
    hash_len_prefixed_bytes(&mut hasher, req.scope.as_bytes());
    hash_opt_str(&mut hasher, req.room_id.as_deref());
    hash_opt_str(&mut hasher, req.bot_id.as_deref());
    hash_opt_str(&mut hasher, req.visibility.as_deref());
    hash_opt_str(&mut hasher, req.origin_evidence_ref.as_deref());
    hash_opt_str(&mut hasher, req.capture_method.as_deref());
    match req.confidence {
        None => hasher.update([0u8]),
        Some(c) => {
            hasher.update([1u8]);
            hasher.update(c.to_bits().to_be_bytes());
        }
    }
    hash_opt_str(&mut hasher, req.expires_at.as_deref());
    hasher.finalize().into()
}

fn fingerprint_memory_update(memory_id: &str, req: &MemoryUpdateWireRequest) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"terminalq:memory_update:v1\0");
    hash_len_prefixed_bytes(&mut hasher, memory_id.as_bytes());
    hasher.update(req.expected_revision.to_be_bytes());
    match req.excluded_from_recall {
        None => hasher.update([0u8]),
        Some(false) => hasher.update([1u8]),
        Some(true) => hasher.update([2u8]),
    }
    hash_opt_nullable_str(&mut hasher, req.expires_at.as_ref());
    hash_opt_str(&mut hasher, req.scope.as_deref());
    hash_opt_nullable_str(&mut hasher, req.room_id.as_ref());
    hash_opt_nullable_str(&mut hasher, req.bot_id.as_ref());
    hash_opt_str(&mut hasher, req.visibility.as_deref());
    hash_opt_str(&mut hasher, req.confirmation_status.as_deref());
    hasher.finalize().into()
}

fn fingerprint_memory_correct(memory_id: &str, req: &MemoryCorrectWireRequest) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"terminalq:memory_correct:v1\0");
    hash_len_prefixed_bytes(&mut hasher, memory_id.as_bytes());
    hasher.update(req.expected_revision.to_be_bytes());
    hash_opt_str(&mut hasher, req.corrected_subject.as_deref());
    hash_len_prefixed_bytes(&mut hasher, req.corrected_content.as_bytes());
    hash_opt_str(&mut hasher, req.reason.as_deref());
    hash_opt_str(&mut hasher, req.expires_at.as_deref());
    hasher.finalize().into()
}

fn fingerprint_suggestion_decide(
    suggestion_id: &str,
    req: &MemorySuggestionDecisionWireRequest,
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"terminalq:memory_suggestion_decide:v1\0");
    hash_len_prefixed_bytes(&mut hasher, suggestion_id.as_bytes());
    hash_len_prefixed_bytes(&mut hasher, req.decision.as_bytes());
    hasher.update(req.expected_revision.to_be_bytes());
    hash_opt_str(&mut hasher, req.override_scope.as_deref());
    hash_opt_str(&mut hasher, req.override_subject.as_deref());
    hash_opt_str(&mut hasher, req.override_content.as_deref());
    hash_opt_str(&mut hasher, req.expires_at.as_deref());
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

fn deserialize_non_null_f64<'de, D>(deserializer: D) -> Result<Option<f64>, D::Error>
where
    D: Deserializer<'de>,
{
    f64::deserialize(deserializer).map(Some)
}

fn deserialize_optional_nullable_string<'de, D>(
    deserializer: D,
) -> Result<Option<Option<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_forget_before_cache_insert_tombstones_entry_without_retaining_content() {
        let cache: MemoryIdempotencyCache = Arc::new(Mutex::new(BoundedIdempotencyMap::default()));
        let fingerprint = [7u8; 32];

        // Simulate concurrent DELETE committing and invalidating `mem_race_01`
        // before an in-flight mutation inserts its cached response.
        invalidate_idempotency_for_memory(&cache, "mem_race_01");
        store_idempotency(
            &cache,
            "prn_owner_human",
            "memory_update",
            "idem_race_001",
            fingerprint,
            vec!["mem_race_01".to_owned()],
            StatusCode::OK,
            serde_json::json!({ "subject": "Sensitive secret", "content": "Private body" }),
        );

        let guard = cache.lock().expect("lock cache");
        let entry = guard
            .get(&(
                "prn_owner_human".to_owned(),
                "memory_update".to_owned(),
                "idem_race_001".to_owned(),
            ))
            .expect("tombstone entry present");
        assert!(matches!(entry.outcome, CachedIdempotencyOutcome::Forgotten));
        drop(guard);

        let replayed = check_idempotency(
            &cache,
            "prn_owner_human",
            "memory_update",
            "idem_race_001",
            &fingerprint,
            "/api/v1/memories/mem_race_01",
        )
        .expect("replayed tombstone must respond");
        assert_eq!(replayed.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn memory_idempotency_bounds_principals_and_prunes_idle_locks() {
        let cache: MemoryIdempotencyCache = Arc::new(Mutex::new(BoundedIdempotencyMap::default()));
        for i in 0..(MAX_TRACKED_PRINCIPALS + 10) {
            let pid = format!("prn_mem_scale_{i:04}");
            let key = format!("idem_mem_{i:04}");
            {
                let _lock = acquire_idempotency_lock(&cache, &pid, "memory_create", &key)
                    .await
                    .expect("acquire lock");
                store_idempotency(
                    &cache,
                    &pid,
                    "memory_create",
                    &key,
                    [i as u8; 32],
                    vec![],
                    StatusCode::CREATED,
                    serde_json::json!({ "ok": true }),
                );
            }
        }
        let guard = cache.lock().expect("lock cache");
        assert!(guard.principals.len() <= MAX_TRACKED_PRINCIPALS);
        assert_eq!(guard.in_flight_locks.len(), 0);
    }
}
