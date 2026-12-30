//! Live-mode Night Wire submission, versioned mandate re-briefing, room snapshot,
//! and durable SSE routes over identical `/api/v1` room contracts
//! (`terminalq-07-live-intelligence:T708`).
//!
//! Enforces strict live-mode semantics:
//! - Mounted exclusively in `--mode live`; `--mode synthetic` keeps all live
//!   routes and outbound HTTP adapters inactive and deterministic.
//! - Calls `terminalq-live`'s [`LiveNightWireOrchestrator`] (`MARA`, `VIGIL`,
//!   `QUILL`, `LEDGER` -> `ATLAS`) backed by `LocalAnvilAdapter` over loopback
//!   `127.0.0.1` with zero paid API spend (`NoPaidSpend`) and D003 strict
//!   completion.
//! - Persists live room state, revisions, artifacts, idempotency records, and
//!   durable SSE events atomically in SQLite (`BEGIN IMMEDIATE`) so restarts
//!   preserve snapshots, watermarks, idempotency, and unique event IDs.
//! - Missing local portfolio or missing/unreachable local Anvil router endpoint
//!   fails closed with RFC 9457 `503 UnavailableProblem` (`Cache-Control: no-store`),
//!   never reading the synthetic store or leaking raw upstream payloads.
//! - Preserves separate read-vs-disclosure visibility (`OwnerOnly` keyed to the
//!   submitting portfolio owner across contributions, briefings, verdicts,
//!   mandates, books, evidence, and SSE frames) and immediate `RevocationBus`
//!   barriers (`403 Forbidden`).

#![forbid(unsafe_code)]

use crate::auth::{AuthState, LOCAL_OWNER_DISPLAY_NAME, LOCAL_OWNER_PRINCIPAL_ID};
use crate::config::Mode;
use crate::errors::{ForbiddenCode, NotFoundCode, ProblemDetails, ProblemFieldError};
use crate::live_portfolio::{
    LiveEventLog, LivePortfolioService, StoredLivePortfolioBundle,
    expected_revision_fingerprint_value, json_no_store, parse_strict_json_body,
    resolve_live_caller, validation_no_store,
};
use crate::night_wire_mandate::{
    MandateArtifact, MandateUpdateRequest, MandateUpdateResult, RebriefStatus,
    mandate_conflict_response,
};
use crate::policy_guard::apply_no_store_headers;
use crate::routes;
use crate::sse::LIVE_OWNER_ONLY_EVENT_ID_PREFIX;
use crate::submission::{SubmissionRequest, safe_room_instance};
use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::rejection::{BytesRejection, PathRejection};
use axum::extract::{Path, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use chrono::{DateTime, SecondsFormat, Utc};
use futures_util::stream;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::str::FromStr;
use std::sync::Arc;
use terminalq_domain::bot_run::{ExecutionGeneration, TurnId};
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::room::RoomId;
use terminalq_finance::{
    CapStatusKind, Coverage, DispatchStance, FinanceError, Horizon, MandateConfig, NightWireAgent,
    ProvenanceStatus, RiskBand, TargetMix, compute_portfolio_drift, evaluate_cap_policy,
    format_signed_pts, format_tenths_pct,
};
use terminalq_live::adapters::{EvidenceCacheStatus, EvidenceFreshnessStatus, LiveProviderKind};
use terminalq_live::conflict_ledger::{ConflictLedgerConfig, LiveObservationBatch};
use terminalq_live::disclosure::{DisclosureBarrier, LiveBriefingHistory, PublicationVisibility};
use terminalq_live::live_adapters::{OptInLiveObservationSource, StoreDisclosureVerifier};
use terminalq_live::live_policy::validate_loopback_endpoint;
use terminalq_live::orchestrator::{
    LiveNightWireOrchestrator, LiveNightWireRequest, LiveNightWireResult, LiveOrchestratorConfig,
    LivePortfolioContext, OrchestrationError,
};
use terminalq_runtime::night_wire::{
    BriefingArtifact, DispatchSummary, DurableDissentItem, FilingProgress, FilingStep,
    PrincipalAttribution, RoomDescriptor, SnapshotArtifact, SnapshotContribution, SnapshotCounts,
    SnapshotWatermark, SubmissionResult, SubmissionStatus, VerdictArtifact,
};
use terminalq_runtime::night_wire_mandate::{
    BookArtifact, BookCapStatusArtifact, BookPosition, BookTotals, LedgerArtifact, MandateCap,
    MandateConflictCode, MandateTarget, ProvenanceLedgerEntry,
};
use terminalq_runtime::revocation_bus::DisclosureAudienceScope;
use terminalq_store::dispatch::EventDispatchHandle;
use tokio::sync::Mutex;

const MAX_LIVE_ROOM_JSON_BODY_BYTES: usize = 64 * 1024;
const DEFAULT_LIVE_MODEL_ID: &str = "anvil/llm.primary";
const FALLBACK_SUBMISSION_INSTANCE: &str = "/api/v1/rooms/_/submissions";
const FALLBACK_MANDATE_INSTANCE: &str = "/api/v1/rooms/_/mandate";
const FALLBACK_SNAPSHOT_INSTANCE: &str = "/api/v1/rooms/_/snapshot";
const LIVE_EVENTS_INSTANCE: &str = "/api/v1/rooms/events";

/// Default hard upper bound on live rooms retained in [`LiveNightWireService`]'s
/// in-memory LRU cache (`TQ-116`). Evicted rooms rehydrate transparently from
/// SQLite `live_night_wire_rooms` on next access.
pub const DEFAULT_MAX_CACHED_LIVE_ROOMS: usize = 256;
/// Default hard upper bound on idle per-room mutation locks retained in memory
/// (`TQ-116`).
pub const DEFAULT_MAX_ROOM_MUTATION_LOCKS: usize = 256;
/// Default hard upper bound on idempotency records retained per room in
/// `submission_idempotency` and `mandate_idempotency` (`TQ-116`).
pub const DEFAULT_MAX_IDEMPOTENCY_ENTRIES_PER_ROOM: usize = 512;
/// Default hard upper bound on per-room `disclosure_ids` mappings (`TQ-116`).
pub const DEFAULT_MAX_DISCLOSURE_IDS_PER_ROOM: usize = 256;

/// Deterministic capacity caps for [`LiveNightWireService`] in-memory and
/// per-room caches (`TQ-116`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveNightWireBounds {
    pub max_cached_rooms: usize,
    pub max_room_mutation_locks: usize,
    pub max_idempotency_entries_per_room: usize,
    pub max_disclosure_ids_per_room: usize,
}

impl Default for LiveNightWireBounds {
    fn default() -> Self {
        Self {
            max_cached_rooms: DEFAULT_MAX_CACHED_LIVE_ROOMS,
            max_room_mutation_locks: DEFAULT_MAX_ROOM_MUTATION_LOCKS,
            max_idempotency_entries_per_room: DEFAULT_MAX_IDEMPOTENCY_ENTRIES_PER_ROOM,
            max_disclosure_ids_per_room: DEFAULT_MAX_DISCLOSURE_IDS_PER_ROOM,
        }
    }
}

/// Live cache occupancy snapshot for [`LiveNightWireService`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveNightWireCacheStats {
    pub cached_rooms: usize,
    pub room_mutation_locks: usize,
}

/// Boxed async future returned by [`LiveObservationSource::load_observations_for_book`].
pub type ObservationFuture<'a> = Pin<Box<dyn Future<Output = LiveObservationBatch> + Send + 'a>>;

/// Pluggable read-only live observation provider for live Night Wire rooms.
///
/// Production live mode uses [`OptInLiveObservationSourceAdapter`] backed by
/// [`OptInLiveObservationSource`] (strictly gated by `TERMINALQ_LIVE_OPT_IN`).
/// Tests may inject [`StaticLiveObservationSource`] for deterministic replay.
pub trait LiveObservationSource: Send + Sync + fmt::Debug {
    fn load_observations(&self, room_id: &str, now: DateTime<Utc>) -> LiveObservationBatch;

    /// Asynchronously fetches real read-only observations for the authenticated
    /// owner, active portfolio `service_binding_id`, and portfolio symbols
    /// (defaulting to synchronous [`Self::load_observations`]).
    fn load_observations_for_book<'a>(
        &'a self,
        room_id: &'a str,
        _owner_principal_id: &'a PrincipalId,
        _service_binding_id: Option<&'a str>,
        _policy_version: u64,
        _symbols: &'a [String],
        now: DateTime<Utc>,
    ) -> ObservationFuture<'a> {
        let batch = self.load_observations(room_id, now);
        Box::pin(async move { batch })
    }
}

/// Production opt-in live observation source adapter wired to real read-only
/// market/macro/SEC adapters, sharing [`LivePortfolioService`]'s cache
/// revocation bus and synchronized with its provider health registry
/// (`TQ-106`, `F-01`, `F-02`).
#[derive(Debug, Clone)]
pub struct OptInLiveObservationSourceAdapter {
    inner: OptInLiveObservationSource,
    portfolio: LivePortfolioService,
}

impl OptInLiveObservationSourceAdapter {
    pub fn from_portfolio(portfolio: LivePortfolioService) -> Self {
        let inner = OptInLiveObservationSource::new(
            portfolio.adapters_config().clone(),
            Arc::clone(portfolio.cache_revocation_bus()),
        );
        Self { inner, portfolio }
    }
}

impl LiveObservationSource for OptInLiveObservationSourceAdapter {
    fn load_observations(&self, _room_id: &str, _now: DateTime<Utc>) -> LiveObservationBatch {
        // Synchronous callers without book/owner context fail closed with zero synthetic data.
        LiveObservationBatch::new()
    }

    fn load_observations_for_book<'a>(
        &'a self,
        _room_id: &'a str,
        owner_principal_id: &'a PrincipalId,
        service_binding_id: Option<&'a str>,
        policy_version: u64,
        symbols: &'a [String],
        now: DateTime<Utc>,
    ) -> ObservationFuture<'a> {
        Box::pin(async move {
            let batch = self
                .inner
                .fetch_observations_for_binding(
                    owner_principal_id,
                    service_binding_id,
                    policy_version,
                    symbols,
                    now,
                )
                .await;
            for health_input in self.inner.provider_health_inputs_from_batch(&batch, now) {
                self.portfolio.registry().upsert_provider(health_input);
            }
            batch
        })
    }
}

/// Static/recorded observation source useful for deterministic live API tests
/// and cached mandate re-briefing replay verification.
#[derive(Debug, Clone)]
pub struct StaticLiveObservationSource {
    batch: Arc<std::sync::RwLock<LiveObservationBatch>>,
}

impl StaticLiveObservationSource {
    pub fn new(batch: LiveObservationBatch) -> Self {
        Self {
            batch: Arc::new(std::sync::RwLock::new(batch)),
        }
    }

    pub fn replace(&self, batch: LiveObservationBatch) {
        if let Ok(mut guard) = self.batch.write() {
            *guard = batch;
        }
    }
}

impl LiveObservationSource for StaticLiveObservationSource {
    fn load_observations(&self, _room_id: &str, _now: DateTime<Utc>) -> LiveObservationBatch {
        self.batch
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }
}

/// Configuration knobs for live Night Wire API orchestration.
#[derive(Debug, Clone)]
pub struct LiveNightWireOptions {
    pub model_id: String,
    pub required_provider_kinds: Vec<LiveProviderKind>,
    pub conflict_ledger_config: ConflictLedgerConfig,
    pub default_room_id: String,
    pub default_room_title: String,
}

impl Default for LiveNightWireOptions {
    fn default() -> Self {
        Self {
            model_id: DEFAULT_LIVE_MODEL_ID.to_owned(),
            required_provider_kinds: Vec::new(),
            conflict_ledger_config: ConflictLedgerConfig::default(),
            default_room_id: "room_live_desk".to_owned(),
            default_room_title: "Live Night Wire Desk".to_owned(),
        }
    }
}

/// Additive live `EvidenceItem` matching `contracts/openapi.yaml#components/schemas/EvidenceItem`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LiveEvidenceItem {
    pub evidence_id: String,
    pub room_id: String,
    pub source_name: String,
    pub source_kind: String,
    pub title: String,
    pub locator: String,
    pub excerpt: String,
    pub observation_time: String,
    pub retrieved_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub freshness_status: Option<EvidenceFreshnessStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_status: Option<EvidenceCacheStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflict_group_id: Option<String>,
}

/// Live room snapshot matching `contracts/openapi.yaml#components/schemas/RoomSnapshot`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LiveRoomSnapshot {
    pub room: RoomDescriptor,
    pub mode: String,
    pub synthetic: bool,
    pub revision: u64,
    pub watermark: SnapshotWatermark,
    pub participants: Vec<Value>,
    pub contributions: Vec<Value>,
    pub artifacts: Vec<SnapshotArtifact>,
    pub evidence: Vec<LiveEvidenceItem>,
    pub counts: SnapshotCounts,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filing: Option<FilingProgress>,
    pub generated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ScopedItem<T> {
    value: T,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    owner_only_principal_id: Option<String>,
}

impl<T> ScopedItem<T> {
    fn visible_to(&self, actor_id: &str) -> bool {
        self.owner_only_principal_id
            .as_deref()
            .is_none_or(|owner| owner == actor_id)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct LiveRoomState {
    room_id: String,
    title: String,
    owner_principal_id: String,
    created_at: String,
    revision: u64,
    mandate_version: u64,
    briefing_version: u64,
    active_mandate: MandateConfig,
    mandates: Vec<ScopedItem<MandateArtifact>>,
    briefings: Vec<ScopedItem<BriefingArtifact>>,
    verdicts: Vec<ScopedItem<VerdictArtifact>>,
    books: Vec<ScopedItem<BookArtifact>>,
    ledgers: Vec<ScopedItem<LedgerArtifact>>,
    contributions: Vec<ScopedItem<SnapshotContribution>>,
    evidence: Vec<ScopedItem<LiveEvidenceItem>>,
    latest_filing: Option<FilingProgress>,
    briefing_history: LiveBriefingHistory,
    policy_version: u64,
    submission_idempotency: HashMap<String, (String, SubmissionResult)>,
    #[serde(default)]
    submission_idempotency_order: VecDeque<String>,
    mandate_idempotency: HashMap<String, (String, MandateUpdateResult)>,
    #[serde(default)]
    mandate_idempotency_order: VecDeque<String>,
    disclosure_ids: HashMap<String, String>,
    #[serde(default)]
    disclosure_ids_order: VecDeque<String>,
}

impl LiveRoomState {
    fn new(
        room_id: &RoomId,
        title: String,
        owner_principal_id: String,
        created_at: String,
    ) -> Self {
        Self {
            room_id: room_id.as_str().to_owned(),
            title,
            owner_principal_id,
            created_at,
            revision: 0,
            mandate_version: 0,
            briefing_version: 0,
            active_mandate: MandateConfig::new(
                RiskBand::Balanced,
                Horizon::TenYear,
                Coverage::UsDm,
            ),
            mandates: Vec::new(),
            briefings: Vec::new(),
            verdicts: Vec::new(),
            books: Vec::new(),
            ledgers: Vec::new(),
            contributions: Vec::new(),
            evidence: Vec::new(),
            latest_filing: None,
            briefing_history: LiveBriefingHistory::new(room_id),
            policy_version: 1,
            submission_idempotency: HashMap::new(),
            submission_idempotency_order: VecDeque::new(),
            mandate_idempotency: HashMap::new(),
            mandate_idempotency_order: VecDeque::new(),
            disclosure_ids: HashMap::new(),
            disclosure_ids_order: VecDeque::new(),
        }
    }

    fn record_submission_idempotency(
        &mut self,
        key: String,
        fingerprint: String,
        result: SubmissionResult,
        cap: usize,
    ) {
        insert_bounded_fifo(
            &mut self.submission_idempotency,
            &mut self.submission_idempotency_order,
            key,
            (fingerprint, result),
            cap,
        );
    }

    fn record_mandate_idempotency(
        &mut self,
        key: String,
        fingerprint: String,
        result: MandateUpdateResult,
        cap: usize,
    ) {
        insert_bounded_fifo(
            &mut self.mandate_idempotency,
            &mut self.mandate_idempotency_order,
            key,
            (fingerprint, result),
            cap,
        );
    }

    fn set_disclosure_id_bounded(
        &mut self,
        owner_principal_id: String,
        disclosure_id: Option<String>,
        cap: usize,
    ) {
        match disclosure_id {
            Some(id) => {
                insert_bounded_fifo(
                    &mut self.disclosure_ids,
                    &mut self.disclosure_ids_order,
                    owner_principal_id,
                    id,
                    cap,
                );
            }
            None => {
                self.disclosure_ids.remove(&owner_principal_id);
                self.disclosure_ids_order
                    .retain(|existing| existing != &owner_principal_id);
            }
        }
    }
}

fn insert_bounded_fifo<V>(
    map: &mut HashMap<String, V>,
    order: &mut VecDeque<String>,
    key: String,
    value: V,
    cap: usize,
) {
    let effective_cap = cap.max(1);
    // Reconcile legacy persisted state whose FIFO order deque was absent.
    if order.is_empty() && !map.is_empty() {
        let mut keys: Vec<String> = map.keys().cloned().collect();
        keys.sort();
        for existing in keys {
            order.push_back(existing);
        }
    }
    order.retain(|existing| existing != &key);
    order.push_back(key.clone());
    map.insert(key.clone(), value);
    while map.len() > effective_cap {
        let evict_pos = order.iter().position(|candidate| candidate != &key);
        if let Some(pos) = evict_pos {
            if let Some(evicted_key) = order.remove(pos) {
                map.remove(&evicted_key);
                continue;
            }
        }
        let fallback_key = map
            .keys()
            .filter(|candidate| *candidate != &key)
            .min()
            .cloned();
        if let Some(evicted_key) = fallback_key {
            map.remove(&evicted_key);
            order.retain(|existing| existing != &evicted_key);
        } else {
            break;
        }
    }
}

#[derive(Debug, Default)]
struct LiveRoomCache {
    entries: HashMap<String, LiveRoomState>,
    lru_order: VecDeque<String>,
}

impl LiveRoomCache {
    fn touch(&mut self, room_id: &str) {
        self.lru_order.retain(|existing| existing != room_id);
        self.lru_order.push_back(room_id.to_owned());
    }

    fn get_cloned(&mut self, room_id: &str) -> Option<LiveRoomState> {
        let cloned = self.entries.get(room_id).cloned()?;
        self.touch(room_id);
        Some(cloned)
    }

    fn insert_bounded(&mut self, room_id: String, state: LiveRoomState, cap: usize) {
        insert_bounded_fifo(&mut self.entries, &mut self.lru_order, room_id, state, cap);
    }

    fn trim_to_cap(&mut self, cap: usize) {
        let effective_cap = cap.max(1);
        while self.entries.len() > effective_cap {
            if let Some(evicted_id) = self.lru_order.pop_front() {
                self.entries.remove(&evicted_id);
            } else if let Some(evicted_id) = self.entries.keys().min().cloned() {
                self.entries.remove(&evicted_id);
            } else {
                break;
            }
        }
    }
}

#[derive(Debug, Default)]
struct LiveRoomLockTable {
    locks: HashMap<String, Arc<Mutex<()>>>,
    lru_order: VecDeque<String>,
}

impl LiveRoomLockTable {
    fn touch(&mut self, room_id: &str) {
        self.lru_order.retain(|existing| existing != room_id);
        self.lru_order.push_back(room_id.to_owned());
    }

    fn get_or_insert(&mut self, room_id: &str, cap: usize) -> Arc<Mutex<()>> {
        let effective_cap = cap.max(1);
        if let Some(existing) = self.locks.get(room_id).cloned() {
            self.touch(room_id);
            return existing;
        }
        self.prune_idle(effective_cap.saturating_sub(1));
        let lock = Arc::new(Mutex::new(()));
        self.locks.insert(room_id.to_owned(), Arc::clone(&lock));
        self.touch(room_id);
        lock
    }

    fn prune_idle(&mut self, target_max: usize) {
        while self.locks.len() > target_max {
            let idle_pos = self.lru_order.iter().position(|candidate| {
                self.locks
                    .get(candidate)
                    .is_some_and(|lock| Arc::strong_count(lock) == 1)
            });
            if let Some(pos) = idle_pos {
                if let Some(evicted_id) = self.lru_order.remove(pos) {
                    self.locks.remove(&evicted_id);
                    continue;
                }
            }
            break;
        }
    }
}

fn idempotency_map_key(actor_id: &str, idempotency_key: &str) -> String {
    format!("{actor_id}\x1f{idempotency_key}")
}

#[derive(Clone)]
struct DurableStoreBridge {
    pool: sqlx::SqlitePool,
    dispatcher: Option<EventDispatchHandle>,
    sse: Option<crate::sse::SseService>,
}

/// Service orchestrating live-mode Night Wire submissions, versioned mandate
/// re-briefings, snapshots, and durable SSE streams.
#[derive(Clone)]
pub struct LiveNightWireService {
    portfolio: LivePortfolioService,
    orchestrator: Option<Arc<LiveNightWireOrchestrator>>,
    observations: Arc<dyn LiveObservationSource>,
    options: LiveNightWireOptions,
    bounds: LiveNightWireBounds,
    rooms: Arc<Mutex<LiveRoomCache>>,
    room_mutation_locks: Arc<Mutex<LiveRoomLockTable>>,
    durable_store: Option<DurableStoreBridge>,
}

impl fmt::Debug for LiveNightWireService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LiveNightWireService")
            .field("portfolio", &self.portfolio)
            .field("orchestrator_configured", &self.orchestrator.is_some())
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

impl LiveNightWireService {
    /// Creates a live Night Wire service from [`LivePortfolioService`] wired to
    /// the real opt-in live observation adapter source and SQLite-backed
    /// [`StoreDisclosureVerifier`] (`TQ-106`).
    ///
    /// When `portfolio.live_dependencies()` specifies `opt_in: true` and a valid
    /// canonical IPv4 loopback `http://127.0.0.1:<port>` endpoint, constructs a
    /// loopback-only [`LiveNightWireOrchestrator`] with `NoPaidSpend` and a real
    /// SQLite-backed [`DisclosureBarrier`]. When unconfigured, keeps
    /// `orchestrator = None` so live room mutations fail closed with HTTP `503`.
    pub fn from_portfolio(portfolio: LivePortfolioService) -> Self {
        let mut options = LiveNightWireOptions::default();
        if let Some(ref model_id) = portfolio.adapters_config().model_id {
            options.model_id = model_id.clone();
        }
        let orchestrator = build_default_orchestrator(&portfolio, &options);
        let observations = Arc::new(OptInLiveObservationSourceAdapter::from_portfolio(
            portfolio.clone(),
        ));
        Self::with_components(portfolio, orchestrator, observations, options)
    }

    /// Creates a live Night Wire service with explicit orchestrator, observation
    /// source, and options (used by integration tests and production wiring).
    pub fn with_components(
        portfolio: LivePortfolioService,
        orchestrator: Option<Arc<LiveNightWireOrchestrator>>,
        observations: Arc<dyn LiveObservationSource>,
        options: LiveNightWireOptions,
    ) -> Self {
        // Seed authoritative owner for the default live room upfront so non-owner
        // callers can never lazily claim ownership (F-02).
        portfolio.set_room_owner(&options.default_room_id, LOCAL_OWNER_PRINCIPAL_ID);
        Self {
            portfolio,
            orchestrator,
            observations,
            options,
            bounds: LiveNightWireBounds::default(),
            rooms: Arc::new(Mutex::new(LiveRoomCache::default())),
            room_mutation_locks: Arc::new(Mutex::new(LiveRoomLockTable::default())),
            durable_store: None,
        }
    }

    /// Attaches the authoritative `live/store.sqlite3` durable store, event
    /// dispatcher, and SSE service so store-backed rooms commit live Night Wire
    /// events and compute `snapshot.watermark.event_seq` in the single
    /// authoritative `durable_events` sequence space (`F001`).
    pub fn with_durable_store(
        mut self,
        pool: sqlx::SqlitePool,
        dispatcher: Option<EventDispatchHandle>,
        sse: Option<crate::sse::SseService>,
    ) -> Self {
        self.durable_store = Some(DurableStoreBridge {
            pool,
            dispatcher,
            sse,
        });
        self
    }

    /// Overrides the deterministic capacity bounds on cached live rooms,
    /// per-room mutation locks, and per-room idempotency/disclosure maps
    /// (`TQ-116`).
    pub fn with_bounds(mut self, bounds: LiveNightWireBounds) -> Self {
        assert!(
            bounds.max_cached_rooms > 0
                && bounds.max_room_mutation_locks > 0
                && bounds.max_idempotency_entries_per_room > 0
                && bounds.max_disclosure_ids_per_room > 0,
            "LiveNightWireBounds caps must be positive"
        );
        self.bounds = bounds;
        if let Ok(mut rooms) = self.rooms.try_lock() {
            rooms.trim_to_cap(bounds.max_cached_rooms);
        }
        if let Ok(mut locks) = self.room_mutation_locks.try_lock() {
            locks.prune_idle(bounds.max_room_mutation_locks);
        }
        self
    }

    pub const fn bounds(&self) -> LiveNightWireBounds {
        self.bounds
    }

    /// Returns current in-memory room cache and mutation-lock table occupancy.
    pub async fn cache_stats(&self) -> LiveNightWireCacheStats {
        let cached_rooms = self.rooms.lock().await.entries.len();
        let room_mutation_locks = self.room_mutation_locks.lock().await.locks.len();
        LiveNightWireCacheStats {
            cached_rooms,
            room_mutation_locks,
        }
    }

    /// Returns whether `room_id` is currently resident in the bounded in-memory
    /// room cache without disturbing LRU order or triggering SQLite hydration.
    pub async fn is_room_cached(&self, room_id: &str) -> bool {
        self.rooms.lock().await.entries.contains_key(room_id)
    }

    /// Returns `(submission_idempotency_len, mandate_idempotency_len, disclosure_ids_len)`
    /// for a currently cached room without mutating LRU order.
    pub async fn cached_room_map_counts(&self, room_id: &str) -> Option<(usize, usize, usize)> {
        let rooms = self.rooms.lock().await;
        rooms.entries.get(room_id).map(|room| {
            (
                room.submission_idempotency.len(),
                room.mandate_idempotency.len(),
                room.disclosure_ids.len(),
            )
        })
    }

    pub fn portfolio(&self) -> &LivePortfolioService {
        &self.portfolio
    }

    pub fn options(&self) -> &LiveNightWireOptions {
        &self.options
    }

    async fn room_mutation_lock(&self, room_id: &str) -> Arc<Mutex<()>> {
        let mut locks = self.room_mutation_locks.lock().await;
        locks.get_or_insert(room_id, self.bounds.max_room_mutation_locks)
    }

    /// Registers an authorized live room and its authoritative owner after
    /// validating the room identifier (F-02, F-13).
    pub async fn register_room(&self, room_id: &str, title: &str, owner_principal_id: &str) {
        let Ok(parsed) = RoomId::parse(room_id) else {
            return;
        };
        self.portfolio.set_room_owner(room_id, owner_principal_id);
        let created_at = self
            .portfolio
            .now()
            .to_rfc3339_opts(SecondsFormat::Secs, true);
        let mut rooms = self.rooms.lock().await;
        if rooms.entries.contains_key(room_id) {
            rooms.touch(room_id);
            return;
        }
        rooms.insert_bounded(
            room_id.to_owned(),
            LiveRoomState::new(
                &parsed,
                title.to_owned(),
                owner_principal_id.to_owned(),
                created_at,
            ),
            self.bounds.max_cached_rooms,
        );
    }

    /// Attaches an invocation-bound `disclosure_id` for `(room_id, owner_principal_id)`
    /// to be verified by the orchestrator's [`DisclosureBarrier`] during convening.
    ///
    /// Hydrates evicted rooms from SQLite and persists the updated `LiveRoomState`
    /// so disclosure bindings survive LRU room eviction and restarts (`F003`).
    pub async fn set_disclosure_id(
        &self,
        room_id: &str,
        owner_principal_id: &str,
        disclosure_id: Option<String>,
    ) {
        let Ok(parsed) = RoomId::parse(room_id) else {
            return;
        };
        let room_lock = self.room_mutation_lock(room_id).await;
        let _room_guard = room_lock.lock().await;
        let Ok(mut room) = load_or_init_live_room(self, &parsed).await else {
            return;
        };
        room.set_disclosure_id_bounded(
            owner_principal_id.to_owned(),
            disclosure_id,
            self.bounds.max_disclosure_ids_per_room,
        );
        if self.portfolio.mode() == Mode::Live {
            let updated_at = self
                .portfolio
                .now()
                .to_rfc3339_opts(SecondsFormat::Secs, true);
            if persist_live_room_state_only(self, &room, &updated_at)
                .await
                .is_err()
            {
                return;
            }
        }
        let mut rooms = self.rooms.lock().await;
        rooms.insert_bounded(room_id.to_owned(), room, self.bounds.max_cached_rooms);
    }

    /// Reads the active `disclosure_id` bound for `(room_id, owner_principal_id)`,
    /// hydrating from SQLite if the room was evicted from the in-memory cache.
    pub async fn disclosure_id(&self, room_id: &str, owner_principal_id: &str) -> Option<String> {
        let parsed = RoomId::parse(room_id).ok()?;
        let room = load_or_init_live_room(self, &parsed).await.ok()?;
        room.disclosure_ids.get(owner_principal_id).cloned()
    }

    /// Returns the recorded versioned briefing count for `room_id`.
    pub async fn briefing_history_len(&self, room_id: &str) -> usize {
        let Ok(parsed) = RoomId::parse(room_id) else {
            return 0;
        };
        load_or_init_live_room(self, &parsed)
            .await
            .map_or(0, |room| room.briefing_history.all_versions().len())
    }
}

fn build_default_orchestrator(
    portfolio: &LivePortfolioService,
    options: &LiveNightWireOptions,
) -> Option<Arc<LiveNightWireOrchestrator>> {
    if portfolio.mode() != Mode::Live {
        return None;
    }
    let deps = portfolio.live_dependencies();
    if !deps.opt_in {
        return None;
    }
    let endpoint = deps
        .endpoint
        .as_deref()
        .filter(|value| !value.trim().is_empty())?;
    if validate_loopback_endpoint(endpoint).is_err() {
        return None;
    }
    let mut cfg = LiveOrchestratorConfig::loopback(endpoint, &options.model_id);
    cfg.local_router_auth_header = crate::router_access::authorization(endpoint).ok()?;
    let verifier = StoreDisclosureVerifier::new(
        portfolio.live_store_path().to_path_buf(),
        portfolio.disclosure_consumption_db_path(),
    );
    let barrier = Arc::new(DisclosureBarrier::new(
        Arc::clone(portfolio.revocation_bus()),
        Arc::new(verifier),
    ));
    LiveNightWireOrchestrator::new(cfg, barrier)
        .ok()
        .map(Arc::new)
}

fn collect_bundle_symbols(bundle: &StoredLivePortfolioBundle) -> Vec<String> {
    let mut symbols: Vec<String> = bundle
        .book
        .valued_portfolio
        .holdings
        .iter()
        .map(|h| h.symbol.clone())
        .collect();
    if let Some(ref wl) = bundle.book.watchlist {
        for entry in &wl.entries {
            symbols.push(entry.symbol.clone());
        }
    }
    symbols
}

// ============================================================================
// Durable Live Room Persistence (F-04, F-05)
// ============================================================================

enum RoomLoadError {
    NotFound,
    Unavailable,
}

async fn load_or_init_live_room(
    service: &LiveNightWireService,
    room_id: &RoomId,
) -> Result<LiveRoomState, RoomLoadError> {
    let key = room_id.as_str();
    {
        let mut rooms = service.rooms.lock().await;
        if let Some(existing) = rooms.get_cloned(key) {
            return Ok(existing);
        }
    }

    // Hydrate persisted state from the room's authoritative SQLite store:
    // - Store-backed rooms (`durable_store` attached and room exists in
    //   `live/store.sqlite3` `rooms`): read from `live/store.sqlite3` `resource_states`.
    // - Sidecar-only rooms: read from isolated live sidecar `live_night_wire_rooms`.
    // Fail closed on any storage error so transient failures never poison
    // `service.rooms` with a fresh revision-0 room (`F011`, `F-05`, `F-17`).
    if service.portfolio.mode() == Mode::Live {
        let use_durable_store = match service.durable_store.as_ref() {
            Some(bridge) => is_store_backed_room(&bridge.pool, key)
                .await
                .map_err(|_| RoomLoadError::Unavailable)?,
            None => false,
        };
        let persisted: Option<String> = if use_durable_store {
            let bridge = service
                .durable_store
                .as_ref()
                .expect("durable_store checked above");
            let state_res_id = live_room_state_resource_id(key);
            sqlx::query_scalar(
                "SELECT state_json FROM resource_states WHERE resource_id = ? AND room_id = ?",
            )
            .bind(&state_res_id)
            .bind(key)
            .fetch_optional(&bridge.pool)
            .await
            .map_err(|_| RoomLoadError::Unavailable)?
        } else {
            let pool = service
                .portfolio
                .sidecar_pool()
                .await
                .map_err(|_| RoomLoadError::Unavailable)?;
            sqlx::query_scalar("SELECT state_json FROM live_night_wire_rooms WHERE room_id = ?")
                .bind(key)
                .fetch_optional(&pool)
                .await
                .map_err(|_| RoomLoadError::Unavailable)?
        };

        if let Some(json_text) = persisted {
            let state: LiveRoomState =
                serde_json::from_str(&json_text).map_err(|_| RoomLoadError::Unavailable)?;
            let mut rooms = service.rooms.lock().await;
            if let Some(existing) = rooms.get_cloned(key) {
                return Ok(existing);
            }
            rooms.insert_bounded(
                key.to_owned(),
                state.clone(),
                service.bounds.max_cached_rooms,
            );
            return Ok(state);
        }
    }

    // Resolve authoritative owner strictly from room registry / live SQLite rooms table;
    // NEVER assign ownership from the first HTTP caller (F-02).
    let owner_principal_id = service
        .portfolio
        .room_owner(key)
        .await
        .ok_or(RoomLoadError::NotFound)?;

    let title = if key == service.options.default_room_id {
        service.options.default_room_title.clone()
    } else {
        format!("Live Room {key}")
    };
    let created_at = service
        .portfolio
        .now()
        .to_rfc3339_opts(SecondsFormat::Secs, true);
    let fresh = LiveRoomState::new(room_id, title, owner_principal_id, created_at);

    let mut rooms = service.rooms.lock().await;
    if let Some(existing) = rooms.get_cloned(key) {
        return Ok(existing);
    }
    rooms.insert_bounded(
        key.to_owned(),
        fresh.clone(),
        service.bounds.max_cached_rooms,
    );
    Ok(fresh)
}

async fn is_store_backed_room(pool: &sqlx::SqlitePool, room_id: &str) -> Result<bool, sqlx::Error> {
    let exists: i64 = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM rooms WHERE id = ?)")
        .bind(room_id)
        .fetch_one(pool)
        .await?;
    Ok(exists != 0)
}

async fn latest_durable_store_sequence(
    pool: &sqlx::SqlitePool,
    room_id: &str,
) -> Result<i64, sqlx::Error> {
    let seq: i64 = sqlx::query_scalar(
        "SELECT COALESCE(\
            (SELECT MAX(room_sequence) FROM durable_events WHERE room_id = ?), \
            (SELECT last_event_sequence FROM room_mutation_heads WHERE room_id = ?), \
            0\
         )",
    )
    .bind(room_id)
    .bind(room_id)
    .fetch_one(pool)
    .await?;
    Ok(seq)
}

fn live_room_state_resource_id(room_id: &str) -> String {
    format!("nwr_live_{}", live_room_event_tag(room_id))
}

async fn upsert_live_room_state_in_durable_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    room: &LiveRoomState,
    state_json: &str,
    updated_at: &str,
) -> Result<(), sqlx::Error> {
    let state_res_id = live_room_state_resource_id(&room.room_id);
    let rev_i64 = i64::try_from(room.revision.max(1)).unwrap_or(i64::MAX);
    sqlx::query(
        "INSERT OR IGNORE INTO resources (id, owner_principal_id, room_id, created_at) \
         VALUES (?, NULL, ?, ?)",
    )
    .bind(&state_res_id)
    .bind(&room.room_id)
    .bind(updated_at)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "INSERT INTO resource_states (resource_id, room_id, revision, state_json, updated_at) \
         VALUES (?, ?, ?, ?, ?) \
         ON CONFLICT(resource_id) DO UPDATE SET \
             revision = excluded.revision, \
             state_json = excluded.state_json, \
             updated_at = excluded.updated_at",
    )
    .bind(&state_res_id)
    .bind(&room.room_id)
    .bind(rev_i64)
    .bind(state_json)
    .bind(updated_at)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn persist_live_room_state_only(
    service: &LiveNightWireService,
    room: &LiveRoomState,
    updated_at: &str,
) -> Result<(), ()> {
    let state_json = serde_json::to_string(room).map_err(|_| ())?;
    let use_durable_store = match service.durable_store.as_ref() {
        Some(bridge) => is_store_backed_room(&bridge.pool, &room.room_id)
            .await
            .map_err(|_| ())?,
        None => false,
    };
    if use_durable_store {
        let bridge = service
            .durable_store
            .as_ref()
            .expect("durable_store checked above");
        let mut tx = bridge
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|_| ())?;
        upsert_live_room_state_in_durable_tx(&mut tx, room, &state_json, updated_at)
            .await
            .map_err(|_| ())?;
        tx.commit().await.map_err(|_| ())?;
        return Ok(());
    }
    let pool = service.portfolio.sidecar_pool().await.map_err(|_| ())?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.map_err(|_| ())?;
    sqlx::query(
        "INSERT INTO live_night_wire_rooms (room_id, state_json, updated_at)
         VALUES (?, ?, ?)
         ON CONFLICT(room_id) DO UPDATE SET
             state_json = excluded.state_json,
             updated_at = excluded.updated_at",
    )
    .bind(&room.room_id)
    .bind(&state_json)
    .bind(updated_at)
    .execute(&mut *tx)
    .await
    .map_err(|_| ())?;
    tx.commit().await.map_err(|_| ())?;
    Ok(())
}

async fn commit_room_and_events_in_durable_store(
    bridge: &DurableStoreBridge,
    room: &LiveRoomState,
    state_json: &str,
    actor_id: &str,
    events: &[PendingLiveEvent],
    updated_at: &str,
) -> Result<(), ()> {
    // Register owner-only event scopes in-memory before commit (and every
    // OwnerOnly live event also carries the self-describing `evt_live_own_`
    // prefix so restarts and LRU evictions remain fail-closed without sidecar
    // writes, `F009`, `F011`).
    if let Some(ref sse) = bridge.sse {
        for evt in events {
            if let Some(ref owner_id) = evt.owner_only_principal_id {
                sse.record_owner_only_event_scope(&evt.event_id, owner_id);
            }
        }
    }

    let mut tx = bridge
        .pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|_| ())?;

    // Persist LiveRoomState (`resource_states`) AND `durable_events` +
    // `room_mutation_heads` in ONE atomic `BEGIN IMMEDIATE` transaction on
    // `live/store.sqlite3` so a failure can never half-commit or wedge the room
    // (`F011`).
    upsert_live_room_state_in_durable_tx(&mut tx, room, state_json, updated_at)
        .await
        .map_err(|_| ())?;

    if !events.is_empty() {
        sqlx::query(
            "INSERT INTO room_mutation_heads (room_id, revision, last_event_sequence) \
             SELECT id, 0, 0 FROM rooms WHERE id = ? \
             ON CONFLICT(room_id) DO NOTHING",
        )
        .bind(&room.room_id)
        .execute(&mut *tx)
        .await
        .map_err(|_| ())?;

        let current_seq: i64 = sqlx::query_scalar(
            "SELECT COALESCE(\
                (SELECT MAX(room_sequence) FROM durable_events WHERE room_id = ?), \
                (SELECT last_event_sequence FROM room_mutation_heads WHERE room_id = ?), \
                0\
             )",
        )
        .bind(&room.room_id)
        .bind(&room.room_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(|_| ())?;

        let mut sequence = current_seq;
        for evt in events {
            sequence = sequence.checked_add(1).ok_or(())?;
            let payload_json = serde_json::to_string(&evt.payload).map_err(|_| ())?;
            let entity_rev = i64::try_from(evt.entity_revision.max(1)).unwrap_or(i64::MAX);
            sqlx::query(
                "INSERT OR IGNORE INTO resources (id, owner_principal_id, room_id, created_at) \
                 VALUES (?, NULL, ?, ?)",
            )
            .bind(&evt.entity_id)
            .bind(&room.room_id)
            .bind(&evt.occurred_at)
            .execute(&mut *tx)
            .await
            .map_err(|_| ())?;
            sqlx::query(
                "INSERT INTO durable_events ( \
                     event_id, room_id, room_sequence, event_type, entity_id, entity_revision, \
                     cause_kind, actor_principal_id, occurred_at, payload_json \
                 ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(&evt.event_id)
            .bind(&room.room_id)
            .bind(sequence)
            .bind(&evt.event_type)
            .bind(&evt.entity_id)
            .bind(entity_rev)
            .bind(&evt.cause_kind)
            .bind(actor_id)
            .bind(&evt.occurred_at)
            .bind(&payload_json)
            .execute(&mut *tx)
            .await
            .map_err(|_| ())?;
        }

        sqlx::query(
            "UPDATE room_mutation_heads \
             SET last_event_sequence = ? \
             WHERE room_id = ?",
        )
        .bind(sequence)
        .bind(&room.room_id)
        .execute(&mut *tx)
        .await
        .map_err(|_| ())?;
    }

    tx.commit().await.map_err(|_| ())?;
    Ok(())
}

/// Atomically persists the updated [`LiveRoomState`] AND appends every pending
/// durable SSE event in ONE single-database `BEGIN IMMEDIATE` transaction:
/// - For store-backed rooms (present in `live/store.sqlite3`'s `rooms` table
///   when `durable_store` is attached): `resource_states` (`LiveRoomState`),
///   `durable_events`, and `room_mutation_heads` commit atomically inside ONE
///   `live/store.sqlite3` transaction with zero cross-DB split (`F001`, `F011`).
/// - For sidecar-only rooms (or when no `durable_store` bridge is attached):
///   `live_night_wire_rooms` and `live_durable_events` commit atomically inside
///   ONE sidecar SQLite transaction and broadcast via `LiveEventLog` (`F-04`, `F-05`).
async fn commit_room_and_events_atomically(
    service: &LiveNightWireService,
    room: &LiveRoomState,
    actor_id: &str,
    events: Vec<PendingLiveEvent>,
    updated_at: &str,
) -> Result<(), ()> {
    let use_durable_store = match service.durable_store.as_ref() {
        Some(bridge) => is_store_backed_room(&bridge.pool, &room.room_id)
            .await
            .map_err(|_| ())?,
        None => false,
    };

    let state_json = serde_json::to_string(room).map_err(|_| ())?;

    if use_durable_store {
        let bridge = service
            .durable_store
            .as_ref()
            .expect("durable_store checked above");
        commit_room_and_events_in_durable_store(
            bridge,
            room,
            &state_json,
            actor_id,
            &events,
            updated_at,
        )
        .await?;
        {
            let mut rooms = service.rooms.lock().await;
            rooms.insert_bounded(
                room.room_id.clone(),
                room.clone(),
                service.bounds.max_cached_rooms,
            );
        }
        if let Some(ref dispatcher) = bridge.dispatcher {
            dispatcher.wake();
        }
        return Ok(());
    }

    let sidecar_pool = service.portfolio.sidecar_pool().await.map_err(|_| ())?;
    let event_log = service.portfolio.event_log().await.map_err(|_| ())?;
    let mut tx = sidecar_pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|_| ())?;
    sqlx::query(
        "INSERT INTO live_night_wire_rooms (room_id, state_json, updated_at)
         VALUES (?, ?, ?)
         ON CONFLICT(room_id) DO UPDATE SET
             state_json = excluded.state_json,
             updated_at = excluded.updated_at",
    )
    .bind(&room.room_id)
    .bind(&state_json)
    .bind(updated_at)
    .execute(&mut *tx)
    .await
    .map_err(|_| ())?;

    let mut staged = Vec::with_capacity(events.len());
    for evt in events {
        let frame = LiveEventLog::append_in_tx(
            &mut tx,
            &room.room_id,
            &evt.event_id,
            &evt.event_type,
            &evt.entity_id,
            evt.entity_revision,
            &evt.cause_kind,
            actor_id,
            &evt.request_id,
            &evt.occurred_at,
            &evt.payload,
            evt.owner_only_principal_id.as_deref(),
        )
        .await
        .map_err(|_| ())?;
        staged.push(frame);
    }

    tx.commit().await.map_err(|_| ())?;

    // Update bounded in-memory LRU cache and broadcast SSE frames strictly after durable commit.
    {
        let mut rooms = service.rooms.lock().await;
        rooms.insert_bounded(
            room.room_id.clone(),
            room.clone(),
            service.bounds.max_cached_rooms,
        );
    }
    event_log.publish_committed_batch(&staged);
    Ok(())
}

// ============================================================================
// Axum Router & HTTP Handlers
// ============================================================================

#[derive(Clone)]
struct LiveNightWireRouteState {
    auth: AuthState,
    service: LiveNightWireService,
}

/// Builds the live-mode Night Wire REST room router WITHOUT mounting
/// `/api/v1/rooms/{room_id}/events` so durable [`crate::sse`] can own the
/// canonical SSE route without collision (`TQ-114`).
pub fn router_without_events(auth: AuthState, service: LiveNightWireService) -> Router {
    Router::new()
        .route("/api/v1/rooms/{room_id}/submissions", post(live_submit))
        .route(
            "/api/v1/rooms/{room_id}/mandate",
            patch(live_update_mandate),
        )
        .route("/api/v1/rooms/{room_id}/snapshot", get(live_room_snapshot))
        .with_state(LiveNightWireRouteState { auth, service })
}

/// Builds the live-mode Night Wire room router over identical `/api/v1` paths,
/// including sidecar SSE when no durable `SseService` is mounted.
pub fn router(auth: AuthState, service: LiveNightWireService) -> Router {
    router_without_events(auth.clone(), service.clone()).merge(
        Router::new()
            .route("/api/v1/rooms/{room_id}/events", get(live_room_events))
            .with_state(LiveNightWireRouteState { auth, service }),
    )
}

async fn live_submit(
    State(state): State<LiveNightWireRouteState>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let (session, _caller) = match resolve_live_caller(
        &state.auth,
        state.service.portfolio.mode(),
        &headers,
        &Method::POST,
        FALLBACK_SUBMISSION_INSTANCE,
    ) {
        Ok(pair) => pair,
        Err(resp) => return resp,
    };

    let room_id_str = match path {
        Ok(Path(room_id)) => room_id,
        Err(_) => {
            return validation_no_store(
                FALLBACK_SUBMISSION_INSTANCE,
                "room_id",
                "invalid_format",
                "Room identifier is invalid.",
            );
        }
    };
    let instance = safe_room_instance(&room_id_str, "submissions");
    let instance = instance.as_str();
    let Ok(room_id) = routes::parse_contract_room_id(&room_id_str) else {
        return validation_no_store(
            instance,
            "room_id",
            "invalid_identifier",
            "Room identifier is invalid.",
        );
    };
    if uri.query().is_some() {
        return validation_no_store(
            instance,
            "$query",
            "not_allowed",
            "Query parameters are not allowed for this operation.",
        );
    }
    if !routes::is_application_json(&headers) {
        return validation_no_store(
            instance,
            "$body",
            "invalid_json",
            "A valid JSON request body is required.",
        );
    }
    let request: SubmissionRequest =
        match parse_strict_json_body(instance, body, MAX_LIVE_ROOM_JSON_BODY_BYTES) {
            Ok(req) => req,
            Err(resp) => return resp,
        };
    if let Err(err) = request.validate() {
        return submission_validation_problem(instance, err);
    }

    // Fail closed with 503 UnavailableProblem when live mode lacks a configured
    // local Anvil orchestrator (never reading synthetic rooms or stores).
    let Some(orchestrator) = state.service.orchestrator.as_ref() else {
        return unavailable_no_store(instance);
    };

    // Authorize room membership.
    let actor_id = session.principal.principal_id.as_str();
    match state
        .service
        .portfolio
        .is_room_member(&room_id_str, actor_id)
        .await
    {
        Some(true) => {}
        Some(false) => {
            let mut resp =
                ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response();
            apply_no_store_headers(&mut resp);
            return resp;
        }
        None => {
            let mut resp =
                ProblemDetails::not_found(NotFoundCode::RoomNotFound, instance).into_response();
            apply_no_store_headers(&mut resp);
            return resp;
        }
    }

    // Serialize per-room mutations to prevent concurrent lost updates / revision races (F-06).
    let room_lock = state.service.room_mutation_lock(&room_id_str).await;
    let _room_guard = room_lock.lock().await;

    let mut room = match load_or_init_live_room(&state.service, &room_id).await {
        Ok(room) => room,
        Err(RoomLoadError::NotFound) => {
            let mut resp =
                ProblemDetails::not_found(NotFoundCode::RoomNotFound, instance).into_response();
            apply_no_store_headers(&mut resp);
            return resp;
        }
        Err(RoomLoadError::Unavailable) => return unavailable_no_store(instance),
    };

    // Check principal-scoped idempotency & optimistic concurrency BEFORE calling orchestrator.
    let fingerprint = compute_submission_fingerprint(actor_id, &room_id_str, &request);
    let idem_key = idempotency_map_key(actor_id, &request.idempotency_key);
    if let Some((stored_fp, cached_result)) = room.submission_idempotency.get(&idem_key) {
        if stored_fp != &fingerprint {
            return submission_conflict_no_store(instance, "conflicting_idempotency_key");
        }
        return json_no_store(StatusCode::OK, cached_result.clone());
    }
    if let Some(expected) = request.expected_revision {
        if expected.unmatchable_guard() != room.revision {
            return submission_conflict_no_store(instance, "stale_revision");
        }
    }

    // Require an imported local live portfolio for the authenticated caller.
    let bundle = match state
        .service
        .portfolio
        .latest_bundle_for_owner(actor_id, None)
        .await
    {
        Ok(Some(bundle)) => bundle,
        Ok(None) | Err(_) => return unavailable_no_store(instance),
    };

    let now = state.service.portfolio.now();
    let now_rfc3339 = now.to_rfc3339_opts(SecondsFormat::Secs, true);
    let enqueued_epoch = state.service.portfolio.revocation_bus().epoch();
    let turn_seq = room.revision.saturating_add(1);

    let Ok(owner_principal) =
        build_human_principal(actor_id, session.principal.display_name.as_str())
    else {
        return internal_no_store(instance);
    };
    let book_symbols = collect_bundle_symbols(&bundle);
    let observations = state
        .service
        .observations
        .load_observations_for_book(
            &room_id_str,
            owner_principal.id(),
            Some(bundle.record.provider_binding_id.as_str()),
            room.policy_version,
            &book_symbols,
            now,
        )
        .await;
    let Ok(turn_id) = TurnId::parse(format!("trn_live_{turn_seq:04}")) else {
        return internal_no_store(instance);
    };
    let Ok(execution_generation) = ExecutionGeneration::new(turn_seq) else {
        return internal_no_store(instance);
    };

    let portfolio_evidence_id = format!("ev_portfolio_{}", &bundle.record.content_sha256[..12]);
    let live_request = LiveNightWireRequest {
        room_id: room_id.clone(),
        owner_principal,
        turn_id,
        execution_generation,
        user_prompt: request.prompt.clone(),
        mandate: room.active_mandate,
        policy_version: room.policy_version,
        enqueued_epoch,
        now,
        observations: observations.clone(),
        conflict_ledger_config: state.service.options.conflict_ledger_config.clone(),
        portfolio_context: Some(LivePortfolioContext {
            book: bundle.book.clone(),
            service_binding_id: bundle.record.provider_binding_id.clone(),
            account_ref: None,
            grant_id: None,
            portfolio_evidence_id: portfolio_evidence_id.clone(),
        }),
        target_audience: DisclosureAudienceScope::RoomMembers,
        disclosure_id: room.disclosure_ids.get(actor_id).cloned(),
        required_provider_kinds: state.service.options.required_provider_kinds.clone(),
    };

    let result = match orchestrator.convene(live_request).await {
        Ok(res) => res,
        Err(OrchestrationError::Revoked { .. }) => {
            let mut resp =
                ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response();
            apply_no_store_headers(&mut resp);
            return resp;
        }
        Err(_) => return unavailable_no_store(instance),
    };

    // Apply onto staged room clone; fail closed on any finance calculation error (F-09).
    let (submission_result, emitted_events) = match apply_live_convening_to_room(
        &mut room,
        &state.service.options.default_room_id,
        &bundle,
        &portfolio_evidence_id,
        &observations,
        &result,
        request.starter_id.as_deref(),
        &now_rfc3339,
    ) {
        Ok(out) => out,
        Err(_) => return unavailable_no_store(instance),
    };
    room.record_submission_idempotency(
        idem_key,
        fingerprint,
        submission_result.clone(),
        state.service.bounds.max_idempotency_entries_per_room,
    );

    // Atomically commit room state + durable SSE events before returning HTTP 200 (F-04, F-05).
    if commit_room_and_events_atomically(
        &state.service,
        &room,
        actor_id,
        emitted_events,
        &now_rfc3339,
    )
    .await
    .is_err()
    {
        return unavailable_no_store(instance);
    }

    state.service.portfolio.registry().set_conflict_counts(
        result.conflict_ledger.conflicts.len() as u32,
        result.conflict_ledger.provider_conflict_counts.clone(),
    );

    json_no_store(StatusCode::OK, submission_result)
}

async fn live_update_mandate(
    State(state): State<LiveNightWireRouteState>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let (session, _caller) = match resolve_live_caller(
        &state.auth,
        state.service.portfolio.mode(),
        &headers,
        &Method::PATCH,
        FALLBACK_MANDATE_INSTANCE,
    ) {
        Ok(pair) => pair,
        Err(resp) => return resp,
    };

    let room_id_str = match path {
        Ok(Path(room_id)) => room_id,
        Err(_) => {
            return validation_no_store(
                FALLBACK_MANDATE_INSTANCE,
                "room_id",
                "invalid_format",
                "Room identifier is invalid.",
            );
        }
    };
    let instance = safe_room_instance(&room_id_str, "mandate");
    let instance = instance.as_str();
    let Ok(room_id) = routes::parse_contract_room_id(&room_id_str) else {
        return validation_no_store(
            instance,
            "room_id",
            "invalid_identifier",
            "Room identifier is invalid.",
        );
    };
    if uri.query().is_some() {
        return validation_no_store(
            instance,
            "$query",
            "not_allowed",
            "Query parameters are not allowed for this operation.",
        );
    }
    if !routes::is_application_json(&headers) {
        return validation_no_store(
            instance,
            "$body",
            "invalid_json",
            "A valid JSON request body is required.",
        );
    }
    let request: MandateUpdateRequest =
        match parse_strict_json_body(instance, body, MAX_LIVE_ROOM_JSON_BODY_BYTES) {
            Ok(req) => req,
            Err(resp) => return resp,
        };
    if let Err(errors) = request.validate() {
        let mut resp = ProblemDetails::validation(instance, errors).into_response();
        apply_no_store_headers(&mut resp);
        return resp;
    }

    // Fail closed with 503 UnavailableProblem when live mode lacks a configured
    // local Anvil orchestrator (never reading synthetic rooms or stores).
    let Some(orchestrator) = state.service.orchestrator.as_ref() else {
        return unavailable_no_store(instance);
    };

    let actor_id = session.principal.principal_id.as_str();
    match state
        .service
        .portfolio
        .is_room_member(&room_id_str, actor_id)
        .await
    {
        Some(true) => {}
        Some(false) => {
            let mut resp =
                ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response();
            apply_no_store_headers(&mut resp);
            return resp;
        }
        None => {
            let mut resp =
                ProblemDetails::not_found(NotFoundCode::RoomNotFound, instance).into_response();
            apply_no_store_headers(&mut resp);
            return resp;
        }
    }

    // Serialize per-room mutations so concurrent mandate updates never lose
    // `briefing_history` versions or observed cache-reuse provenance (F-06).
    let room_lock = state.service.room_mutation_lock(&room_id_str).await;
    let _room_guard = room_lock.lock().await;

    let mut room = match load_or_init_live_room(&state.service, &room_id).await {
        Ok(room) => room,
        Err(RoomLoadError::NotFound) => {
            let mut resp =
                ProblemDetails::not_found(NotFoundCode::RoomNotFound, instance).into_response();
            apply_no_store_headers(&mut resp);
            return resp;
        }
        Err(RoomLoadError::Unavailable) => return unavailable_no_store(instance),
    };

    let fingerprint = compute_mandate_fingerprint(actor_id, &room_id_str, &request);

    if let Some(ref idem_key_raw) = request.idempotency_key {
        let key = idempotency_map_key(actor_id, idem_key_raw);
        if let Some((stored_fp, cached)) = room.mandate_idempotency.get(&key) {
            if stored_fp != &fingerprint {
                return mandate_conflict_no_store(
                    MandateConflictCode::ConflictingIdempotencyKey,
                    instance,
                );
            }
            return json_no_store(StatusCode::OK, cached.clone());
        }
    }

    if let Some(expected) = request.expected_revision {
        if expected.unmatchable_guard() != room.revision {
            return mandate_conflict_no_store(MandateConflictCode::StaleRevision, instance);
        }
    }

    let risk_band = match request.risk_band.as_deref() {
        Some(raw) => match RiskBand::from_str(raw) {
            Ok(v) => v,
            Err(_) => {
                return validation_no_store(
                    instance,
                    "risk_band",
                    "invalid_enum",
                    "Risk band must be one of conservative, balanced, or active.",
                );
            }
        },
        None => room.active_mandate.risk_band,
    };
    let horizon = match request.horizon.as_deref() {
        Some(raw) => match Horizon::from_str(raw) {
            Ok(v) => v,
            Err(_) => {
                return validation_no_store(
                    instance,
                    "horizon",
                    "invalid_enum",
                    "Horizon must be one of 5y, 10y, or 20y.",
                );
            }
        },
        None => room.active_mandate.horizon,
    };
    let coverage = match request.coverage.as_deref() {
        Some(raw) => match Coverage::from_str(raw) {
            Ok(v) => v,
            Err(_) => {
                return validation_no_store(
                    instance,
                    "coverage",
                    "invalid_enum",
                    "Coverage must be one of us, usdm, or global.",
                );
            }
        },
        None => room.active_mandate.coverage,
    };

    let new_mandate = MandateConfig::new(risk_band, horizon, coverage);
    let now = state.service.portfolio.now();
    let now_rfc3339 = now.to_rfc3339_opts(SecondsFormat::Secs, true);

    if new_mandate == room.active_mandate {
        if let Some(existing_mandate) = room
            .mandates
            .iter()
            .rev()
            .find(|m| m.value.status == "current" && m.visible_to(actor_id))
            .map(|m| m.value.clone())
        {
            let result = MandateUpdateResult {
                mandate: existing_mandate,
                room_revision: room.revision,
                changed: false,
                rebrief_status: RebriefStatus::Unchanged,
                superseded_artifact_id: None,
                briefing_artifact_id: None,
            };
            if let Some(ref idem_key_raw) = request.idempotency_key {
                let key = idempotency_map_key(actor_id, idem_key_raw);
                room.record_mandate_idempotency(
                    key,
                    fingerprint,
                    result.clone(),
                    state.service.bounds.max_idempotency_entries_per_room,
                );
                if commit_room_and_events_atomically(
                    &state.service,
                    &room,
                    actor_id,
                    Vec::new(),
                    &now_rfc3339,
                )
                .await
                .is_err()
                {
                    return unavailable_no_store(instance);
                }
            }
            return json_no_store(StatusCode::OK, result);
        }
    }

    // Effective live mandate change requires an imported live portfolio.
    let bundle = match state
        .service
        .portfolio
        .latest_bundle_for_owner(actor_id, None)
        .await
    {
        Ok(Some(bundle)) => bundle,
        Ok(None) | Err(_) => return unavailable_no_store(instance),
    };

    let enqueued_epoch = state.service.portfolio.revocation_bus().epoch();
    let turn_seq = room.revision.saturating_add(1);

    let Ok(owner_principal) =
        build_human_principal(actor_id, session.principal.display_name.as_str())
    else {
        return internal_no_store(instance);
    };
    let book_symbols = collect_bundle_symbols(&bundle);
    let observations = state
        .service
        .observations
        .load_observations_for_book(
            &room_id_str,
            owner_principal.id(),
            Some(bundle.record.provider_binding_id.as_str()),
            room.policy_version,
            &book_symbols,
            now,
        )
        .await;
    let Ok(turn_id) = TurnId::parse(format!("trn_live_rebrief_{turn_seq:04}")) else {
        return internal_no_store(instance);
    };
    let Ok(execution_generation) = ExecutionGeneration::new(turn_seq) else {
        return internal_no_store(instance);
    };

    let portfolio_evidence_id = format!("ev_portfolio_{}", &bundle.record.content_sha256[..12]);
    let rebrief_prompt = format!(
        "Re-brief the live portfolio under the updated mandate ({}).",
        new_mandate.summary()
    );
    let live_request = LiveNightWireRequest {
        room_id: room_id.clone(),
        owner_principal,
        turn_id,
        execution_generation,
        user_prompt: rebrief_prompt,
        mandate: new_mandate,
        policy_version: room.policy_version,
        enqueued_epoch,
        now,
        observations: observations.clone(),
        conflict_ledger_config: state.service.options.conflict_ledger_config.clone(),
        portfolio_context: Some(LivePortfolioContext {
            book: bundle.book.clone(),
            service_binding_id: bundle.record.provider_binding_id.clone(),
            account_ref: None,
            grant_id: None,
            portfolio_evidence_id: portfolio_evidence_id.clone(),
        }),
        target_audience: DisclosureAudienceScope::RoomMembers,
        disclosure_id: room.disclosure_ids.get(actor_id).cloned(),
        required_provider_kinds: state.service.options.required_provider_kinds.clone(),
    };

    let mut staged_history = room.briefing_history.clone();
    let result = match orchestrator
        .rebrief_for_mandate(&mut staged_history, live_request, new_mandate)
        .await
    {
        Ok(res) => res,
        Err(OrchestrationError::Revoked { .. }) => {
            let mut resp =
                ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response();
            apply_no_store_headers(&mut resp);
            return resp;
        }
        Err(_) => return unavailable_no_store(instance),
    };

    let portfolio_owner = bundle.record.owner_principal_id.as_str();
    let owner_only_private = result.visibility == PublicationVisibility::OwnerOnly;
    let mandate_owner_scope = owner_only_private.then(|| portfolio_owner.to_owned());

    // Build mandate artifact via terminalq-finance BEFORE mutating room (F-09).
    let next_mandate_version = room.mandate_version.saturating_add(1);
    let Ok(mandate_artifact) = build_live_mandate_artifact(
        &room.room_id,
        &state.service.options.default_room_id,
        next_mandate_version,
        new_mandate,
        &bundle,
        &now_rfc3339,
    ) else {
        return unavailable_no_store(instance);
    };

    room.briefing_history = staged_history;
    room.active_mandate = new_mandate;
    room.mandate_version = next_mandate_version;

    let superseded_mandate_id = room
        .mandates
        .iter_mut()
        .rev()
        .find(|m| m.value.status == "current" && m.visible_to(portfolio_owner))
        .map(|m| {
            m.value.status = "superseded".to_owned();
            m.value.artifact_id.clone()
        });
    room.mandates.push(ScopedItem {
        value: mandate_artifact.clone(),
        owner_only_principal_id: mandate_owner_scope.clone(),
    });

    let (sub_res, mut events) = match apply_live_convening_to_room(
        &mut room,
        &state.service.options.default_room_id,
        &bundle,
        &portfolio_evidence_id,
        &observations,
        &result,
        None,
        &now_rfc3339,
    ) {
        Ok(out) => out,
        Err(_) => return unavailable_no_store(instance),
    };
    let briefing_id = sub_res.artifact_ids.first().cloned();

    let room_tag = live_room_event_tag(&room.room_id);
    let mandate_event = PendingLiveEvent {
        event_id: live_event_id(
            mandate_owner_scope.is_some(),
            &room_tag,
            format!("mandate_{:04}_{:04}", room.revision, room.mandate_version),
        ),
        event_type: "mandate.updated".to_owned(),
        entity_id: mandate_artifact.artifact_id.clone(),
        entity_revision: mandate_artifact.revision,
        cause_kind: "mutation".to_owned(),
        request_id: format!("req_live_mandate_{:04}", room.revision),
        occurred_at: now_rfc3339.clone(),
        payload: json!({
            "artifact_id": mandate_artifact.artifact_id,
            "revision": mandate_artifact.revision,
            "risk_band": mandate_artifact.risk_band,
            "horizon": mandate_artifact.horizon.as_deref().unwrap_or("10y"),
            "coverage": mandate_artifact.coverage.as_deref().unwrap_or("usdm"),
            "summary": mandate_artifact.summary.as_deref().unwrap_or(""),
            "rebrief_status": "completed",
            "superseded_artifact_id": superseded_mandate_id,
            "briefing_artifact_id": briefing_id,
        }),
        owner_only_principal_id: mandate_owner_scope,
    };
    events.insert(0, mandate_event);

    let update_result = MandateUpdateResult {
        mandate: mandate_artifact,
        room_revision: room.revision,
        changed: true,
        rebrief_status: RebriefStatus::Completed,
        superseded_artifact_id: superseded_mandate_id,
        briefing_artifact_id: briefing_id,
    };

    if let Some(ref idem_key_raw) = request.idempotency_key {
        let key = idempotency_map_key(actor_id, idem_key_raw);
        room.record_mandate_idempotency(
            key,
            fingerprint,
            update_result.clone(),
            state.service.bounds.max_idempotency_entries_per_room,
        );
    }

    // Atomically commit room state + durable SSE events before returning HTTP 200 (F-04, F-05).
    if commit_room_and_events_atomically(&state.service, &room, actor_id, events, &now_rfc3339)
        .await
        .is_err()
    {
        return unavailable_no_store(instance);
    }

    state.service.portfolio.registry().set_conflict_counts(
        result.conflict_ledger.conflicts.len() as u32,
        result.conflict_ledger.provider_conflict_counts.clone(),
    );

    json_no_store(StatusCode::OK, update_result)
}

async fn live_room_snapshot(
    State(state): State<LiveNightWireRouteState>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let (session, _caller) = match resolve_live_caller(
        &state.auth,
        state.service.portfolio.mode(),
        &headers,
        &Method::GET,
        FALLBACK_SNAPSHOT_INSTANCE,
    ) {
        Ok(pair) => pair,
        Err(resp) => return resp,
    };

    let room_id_str = match path {
        Ok(Path(room_id)) => room_id,
        Err(_) => {
            return validation_no_store(
                FALLBACK_SNAPSHOT_INSTANCE,
                "room_id",
                "invalid_format",
                "Room identifier is invalid.",
            );
        }
    };
    let instance = safe_room_instance(&room_id_str, "snapshot");
    let instance = instance.as_str();
    let Ok(room_id) = routes::parse_contract_room_id(&room_id_str) else {
        return validation_no_store(
            instance,
            "room_id",
            "invalid_identifier",
            "Room identifier is invalid.",
        );
    };
    if uri.query().is_some() {
        return validation_no_store(
            instance,
            "$query",
            "not_allowed",
            "Query parameters are not allowed for this operation.",
        );
    }

    let actor_id = session.principal.principal_id.as_str();
    match state
        .service
        .portfolio
        .is_room_member(&room_id_str, actor_id)
        .await
    {
        Some(true) => {}
        Some(false) => {
            let mut resp =
                ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response();
            apply_no_store_headers(&mut resp);
            return resp;
        }
        None => {
            let mut resp =
                ProblemDetails::not_found(NotFoundCode::RoomNotFound, instance).into_response();
            apply_no_store_headers(&mut resp);
            return resp;
        }
    }

    let room = match load_or_init_live_room(&state.service, &room_id).await {
        Ok(room) => room,
        Err(RoomLoadError::NotFound) => {
            let mut resp =
                ProblemDetails::not_found(NotFoundCode::RoomNotFound, instance).into_response();
            apply_no_store_headers(&mut resp);
            return resp;
        }
        Err(RoomLoadError::Unavailable) => return unavailable_no_store(instance),
    };

    // Read `watermark.event_seq` from the room's single authoritative event space
    // (`live/store.sqlite3` for store-backed rooms, sidecar `LiveEventLog` for
    // sidecar-only rooms); fail closed with 503 if unavailable (`F001`, `F-08`).
    let event_seq = match state.service.durable_store.as_ref() {
        Some(bridge) => match is_store_backed_room(&bridge.pool, &room_id_str).await {
            Ok(true) => match latest_durable_store_sequence(&bridge.pool, &room_id_str).await {
                Ok(seq) => seq,
                Err(_) => return unavailable_no_store(instance),
            },
            Ok(false) => {
                let event_log = match state.service.portfolio.event_log().await {
                    Ok(log) => log,
                    Err(_) => return unavailable_no_store(instance),
                };
                match event_log.latest_sequence(&room_id_str).await {
                    Ok(seq) => seq,
                    Err(_) => return unavailable_no_store(instance),
                }
            }
            Err(_) => return unavailable_no_store(instance),
        },
        None => {
            let event_log = match state.service.portfolio.event_log().await {
                Ok(log) => log,
                Err(_) => return unavailable_no_store(instance),
            };
            match event_log.latest_sequence(&room_id_str).await {
                Ok(seq) => seq,
                Err(_) => return unavailable_no_store(instance),
            }
        }
    };

    let now_rfc3339 = state
        .service
        .portfolio
        .now()
        .to_rfc3339_opts(SecondsFormat::Secs, true);

    // Filter ALL contributions, artifacts, and evidence strictly by per-item
    // `owner_only_principal_id` so OwnerOnly private briefings, verdicts,
    // mandates, books, dispatches, and portfolio evidence NEVER leak (F-01, F-03).
    let visible_contributions: Vec<Value> = room
        .contributions
        .iter()
        .filter(|entry| entry.visible_to(actor_id))
        .filter_map(|entry| serde_json::to_value(&entry.value).ok())
        .collect();

    let dispatches_count = room
        .contributions
        .iter()
        .filter(|e| e.visible_to(actor_id) && e.value.kind == "dispatch")
        .count();
    let syntheses_count = room
        .contributions
        .iter()
        .filter(|e| e.visible_to(actor_id) && e.value.kind == "synthesis")
        .count();

    let mut artifacts: Vec<SnapshotArtifact> = Vec::new();
    for m in room.mandates.iter().filter(|m| m.visible_to(actor_id)) {
        artifacts.push(SnapshotArtifact::Mandate(m.value.clone()));
    }
    for b in room.books.iter().filter(|b| b.visible_to(actor_id)) {
        artifacts.push(SnapshotArtifact::Book(b.value.clone()));
    }
    for l in room.ledgers.iter().filter(|l| l.visible_to(actor_id)) {
        artifacts.push(SnapshotArtifact::Ledger(l.value.clone()));
    }
    for b in room.briefings.iter().filter(|b| b.visible_to(actor_id)) {
        artifacts.push(SnapshotArtifact::Briefing(b.value.clone()));
    }
    let mut dissent_items = 0_usize;
    for v in room.verdicts.iter().filter(|v| v.visible_to(actor_id)) {
        dissent_items += v.value.dissent.len();
        artifacts.push(SnapshotArtifact::Verdict(v.value.clone()));
    }

    let visible_evidence: Vec<LiveEvidenceItem> = room
        .evidence
        .iter()
        .filter(|e| e.visible_to(actor_id))
        .map(|e| e.value.clone())
        .collect();

    // Build participant roster & counts dynamically from actual authorized human members + 5 bots (F-11).
    let human_member_ids = state
        .service
        .portfolio
        .room_human_members(&room_id_str)
        .await;
    let mut participants: Vec<Value> = Vec::new();
    let mut human_participants = 0_usize;

    // Owner first
    participants.push(json!({
        "principal_id": room.owner_principal_id,
        "kind": "human",
        "display_name": if room.owner_principal_id == LOCAL_OWNER_PRINCIPAL_ID {
            LOCAL_OWNER_DISPLAY_NAME
        } else {
            "Room Owner"
        },
        "role": "owner",
    }));
    human_participants += 1;

    for member_id in human_member_ids {
        if member_id == room.owner_principal_id {
            continue;
        }
        participants.push(json!({
            "principal_id": member_id,
            "kind": "human",
            "display_name": "Room Member",
            "role": "member",
        }));
        human_participants += 1;
    }

    let bots = [
        ("prn_atlas_bot", "ATLAS", "@atlas"),
        ("prn_mara_bot", "MARA", "@mara"),
        ("prn_vigil_bot", "VIGIL", "@vigil"),
        ("prn_quill_bot", "QUILL", "@quill"),
        ("prn_ledger_bot", "LEDGER", "@ledger"),
    ];
    for (pid, display, handle) in bots {
        participants.push(json!({
            "principal_id": pid,
            "kind": "bot",
            "display_name": display,
            "handle": handle,
            "role": "specialist",
        }));
    }
    let bot_participants = bots.len();
    let total_participants = human_participants + bot_participants;

    let snapshot = LiveRoomSnapshot {
        room: RoomDescriptor {
            room_id: room.room_id.clone(),
            title: room.title.clone(),
            profile: "night_wire".to_owned(),
            owner_principal_id: room.owner_principal_id.clone(),
            revision: room.revision,
            created_at: room.created_at.clone(),
        },
        mode: "live".to_owned(),
        synthetic: false,
        revision: room.revision,
        watermark: SnapshotWatermark {
            event_seq,
            captured_at: now_rfc3339.clone(),
        },
        participants,
        contributions: visible_contributions,
        artifacts,
        evidence: visible_evidence.clone(),
        counts: SnapshotCounts {
            participants: total_participants,
            human_participants,
            bot_participants,
            contributions: dispatches_count + syntheses_count,
            messages: 0,
            dispatches: dispatches_count,
            syntheses: syntheses_count,
            evidence_items: visible_evidence.len(),
            dissent_items,
        },
        filing: room.latest_filing.clone(),
        generated_at: now_rfc3339,
    };

    json_no_store(StatusCode::OK, snapshot)
}

async fn live_room_events(
    State(state): State<LiveNightWireRouteState>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let (session, _caller) = match resolve_live_caller(
        &state.auth,
        state.service.portfolio.mode(),
        &headers,
        &Method::GET,
        LIVE_EVENTS_INSTANCE,
    ) {
        Ok(pair) => pair,
        Err(resp) => return resp,
    };

    if uri.query().is_some() {
        return validation_no_store(
            LIVE_EVENTS_INSTANCE,
            "$query",
            "not_allowed",
            "Query parameters are not allowed for this operation.",
        );
    }

    let room_id_str = match path {
        Ok(Path(room_id)) => room_id,
        Err(_) => {
            return validation_no_store(
                LIVE_EVENTS_INSTANCE,
                "room_id",
                "invalid_format",
                "Room identifier format is invalid.",
            );
        }
    };
    let Ok(room_id) = routes::parse_contract_room_id(&room_id_str) else {
        return validation_no_store(
            LIVE_EVENTS_INSTANCE,
            "room_id",
            "invalid_format",
            "Room identifier format is invalid.",
        );
    };

    let last_event_id_name = HeaderName::from_static("last-event-id");
    let mut cursors = headers.get_all(&last_event_id_name).iter();
    let after_sequence = match cursors.next() {
        Some(value) => match value.to_str() {
            Ok(raw) if cursors.next().is_none() => match parse_decimal_cursor(raw) {
                Ok(seq) => Some(seq),
                Err(()) => {
                    return validation_no_store(
                        LIVE_EVENTS_INSTANCE,
                        "Last-Event-ID",
                        "invalid_format",
                        "Last-Event-ID must be one decimal value.",
                    );
                }
            },
            _ => {
                return validation_no_store(
                    LIVE_EVENTS_INSTANCE,
                    "Last-Event-ID",
                    "invalid_format",
                    "Last-Event-ID must be one decimal value.",
                );
            }
        },
        None => None,
    };

    let actor_id = session.principal.principal_id.as_str();
    match state
        .service
        .portfolio
        .is_room_member(&room_id_str, actor_id)
        .await
    {
        Some(true) => {}
        Some(false) => {
            let mut resp =
                ProblemDetails::forbidden(ForbiddenCode::Forbidden, LIVE_EVENTS_INSTANCE)
                    .into_response();
            apply_no_store_headers(&mut resp);
            return resp;
        }
        None => {
            let mut resp =
                ProblemDetails::not_found(NotFoundCode::RoomNotFound, LIVE_EVENTS_INSTANCE)
                    .into_response();
            apply_no_store_headers(&mut resp);
            return resp;
        }
    }

    let Ok(principal_id) = PrincipalId::parse(actor_id) else {
        return internal_no_store(LIVE_EVENTS_INSTANCE);
    };
    let Ok(event_log) = state.service.portfolio.event_log().await else {
        return unavailable_no_store(LIVE_EVENTS_INSTANCE);
    };
    let Ok(event_stream) = event_log
        .subscribe(&principal_id, &room_id, after_sequence)
        .await
    else {
        return unavailable_no_store(LIVE_EVENTS_INSTANCE);
    };

    let frames = stream::unfold(event_stream, |mut s| async move {
        s.next_frame().await.map(|frame| {
            let bytes = Bytes::from(frame.encode());
            (Ok::<Bytes, std::convert::Infallible>(bytes), s)
        })
    });
    let mut response = Response::new(Body::from_stream(frames));
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    apply_no_store_headers(&mut response);
    response
}

// ============================================================================
// Internal Mapping Helpers
// ============================================================================

struct PendingLiveEvent {
    event_id: String,
    event_type: String,
    entity_id: String,
    entity_revision: u64,
    cause_kind: String,
    request_id: String,
    occurred_at: String,
    payload: Value,
    owner_only_principal_id: Option<String>,
}

fn live_entity_scope_segment(room_id: &str, default_room_id: &str) -> String {
    if room_id == default_room_id {
        String::new()
    } else {
        format!("{}_", live_room_event_tag(room_id))
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_live_convening_to_room(
    room: &mut LiveRoomState,
    default_room_id: &str,
    bundle: &StoredLivePortfolioBundle,
    portfolio_evidence_id: &str,
    observations: &LiveObservationBatch,
    result: &LiveNightWireResult,
    starter_id: Option<&str>,
    now_rfc3339: &str,
) -> Result<(SubmissionResult, Vec<PendingLiveEvent>), FinanceError> {
    let portfolio_owner = bundle.record.owner_principal_id.as_str();
    let owner_only_private = result.visibility == PublicationVisibility::OwnerOnly;

    let next_rev = room.revision.saturating_add(1);
    let next_briefing_version = room.briefing_version.saturating_add(1);
    let scope_seg = live_entity_scope_segment(&room.room_id, default_room_id);

    let book_id = format!("book_live_{scope_seg}{next_briefing_version:04}");
    let book_artifact = build_live_book_artifact(
        &book_id,
        &room.room_id,
        next_briefing_version,
        now_rfc3339,
        bundle,
        result.mandate.risk_band,
    )?;

    // Build initial MandateArtifact BEFORE mutating room if none exists yet (F-09, F-15).
    let initial_mandate = if room.mandates.is_empty() {
        let next_mv = room.mandate_version.saturating_add(1);
        let mandate = build_live_mandate_artifact(
            &room.room_id,
            default_room_id,
            next_mv,
            result.mandate,
            bundle,
            now_rfc3339,
        )?;
        Some((next_mv, mandate))
    } else {
        None
    };

    // All fallible terminalq-finance analytics succeeded; now apply state mutations.
    room.revision = next_rev;
    room.briefing_version = next_briefing_version;
    let rev = room.revision;

    if let Some((mv, mandate)) = initial_mandate {
        room.mandate_version = mv;
        room.mandates.push(ScopedItem {
            value: mandate,
            owner_only_principal_id: owner_only_private.then(|| portfolio_owner.to_owned()),
        });
    }

    let briefing_owner_scope = (owner_only_private && result.lede.contains_private_portfolio)
        .then(|| portfolio_owner.to_owned());
    let has_private_dissent = result
        .dispatches
        .iter()
        .any(|d| d.dissent && d.contains_private_portfolio);
    let verdict_owner_scope = (owner_only_private
        && (result.lede.contains_private_portfolio || has_private_dissent))
        .then(|| portfolio_owner.to_owned());

    // Supersede prior current artifacts in the same visibility scope while preserving history.
    let prior_briefing_id = room
        .briefings
        .iter_mut()
        .rev()
        .find(|b| b.value.status == "current" && b.owner_only_principal_id == briefing_owner_scope)
        .map(|b| {
            b.value.status = "superseded".to_owned();
            b.value.artifact_id.clone()
        });
    for v in &mut room.verdicts {
        if v.value.status == "current" && v.owner_only_principal_id == verdict_owner_scope {
            v.value.status = "superseded".to_owned();
        }
    }
    for b in &mut room.books {
        if b.value.status == "current"
            && b.owner_only_principal_id.as_deref() == Some(portfolio_owner)
        {
            b.value.status = "superseded".to_owned();
        }
    }
    for l in &mut room.ledgers {
        if l.value.status == "current" {
            l.value.status = "superseded".to_owned();
        }
    }

    let submission_id = format!("sub_live_{scope_seg}{rev:04}");
    let request_id = format!("req_live_{scope_seg}{rev:04}");
    let mut events = Vec::new();

    // 1. Filing progress
    let filing = FilingProgress {
        submission_id: submission_id.clone(),
        room_id: room.room_id.clone(),
        status: SubmissionStatus::Filed,
        steps: vec![
            FilingStep {
                step_id: format!("step_route_{rev:04}"),
                label: "Convening live specialists via local Anvil".to_owned(),
                status: "complete".to_owned(),
                started_at: Some(now_rfc3339.to_owned()),
                completed_at: Some(now_rfc3339.to_owned()),
            },
            FilingStep {
                step_id: format!("step_ground_{rev:04}"),
                label: "Verifying citation and finance grounding".to_owned(),
                status: "complete".to_owned(),
                started_at: Some(now_rfc3339.to_owned()),
                completed_at: Some(now_rfc3339.to_owned()),
            },
            FilingStep {
                step_id: format!("step_publish_{rev:04}"),
                label: "Publishing grounded live briefing".to_owned(),
                status: "complete".to_owned(),
                started_at: Some(now_rfc3339.to_owned()),
                completed_at: Some(now_rfc3339.to_owned()),
            },
        ],
        started_at: now_rfc3339.to_owned(),
        completed_at: Some(now_rfc3339.to_owned()),
        scope_explanation: None,
        starter_id: starter_id.map(ToOwned::to_owned),
        convened_ms: Some(result.agent_receipts.iter().map(|r| r.elapsed_ms).sum()),
    };
    let room_tag = live_room_event_tag(&room.room_id);
    room.latest_filing = Some(filing.clone());
    events.push(PendingLiveEvent {
        event_id: format!("evt_live_{room_tag}_filing_{rev:04}"),
        event_type: "submission.filing".to_owned(),
        entity_id: submission_id.clone(),
        entity_revision: rev,
        cause_kind: "submission".to_owned(),
        request_id: request_id.clone(),
        occurred_at: now_rfc3339.to_owned(),
        payload: json!({
            "submission_id": submission_id,
            "step_id": format!("step_publish_{rev:04}"),
            "label": "Publishing grounded live briefing",
            "status": "complete",
        }),
        owner_only_principal_id: None,
    });

    // 2. Specialist dispatches (OwnerOnly keyed to submitting portfolio owner, F-03)
    let mut dispatches = Vec::with_capacity(result.dispatches.len());
    let mut contribution_ids = Vec::with_capacity(result.dispatches.len() + 1);
    let mut base_order = room.contributions.len() as u64;

    for (idx, draft) in result.dispatches.iter().enumerate() {
        base_order += 1;
        let ctb_id = format!("ctb_live_{scope_seg}{rev:04}_{}", idx + 1);
        let author = agent_attribution(draft.agent);
        let stance = dispatch_stance_str(draft.stance).to_owned();
        let item_owner_scope = (owner_only_private && draft.contains_private_portfolio)
            .then(|| portfolio_owner.to_owned());

        dispatches.push(DispatchSummary {
            contribution_id: ctb_id.clone(),
            author: author.clone(),
            title: draft.title.clone(),
            summary: draft.summary.clone(),
            stance: stance.clone(),
        });
        contribution_ids.push(ctb_id.clone());

        let body_text = if draft.observations.is_empty() {
            draft.summary.clone()
        } else {
            format!("{}\n\n{}", draft.summary, draft.observations.join("\n"))
        };
        let latency_ms = result
            .agent_receipts
            .iter()
            .find(|r| r.agent == draft.agent)
            .map(|r| r.elapsed_ms);

        let contribution = SnapshotContribution {
            contribution_id: ctb_id.clone(),
            room_id: room.room_id.clone(),
            order: base_order,
            author: author.clone(),
            kind: "dispatch".to_owned(),
            title: draft.title.clone(),
            summary: draft.summary.clone(),
            body: body_text,
            status: "filed".to_owned(),
            stance: Some(stance.clone()),
            revision: 1,
            created_at: now_rfc3339.to_owned(),
            evidence_ids: draft.citations.clone(),
            linked_contribution_ids: Vec::new(),
            latency_ms,
            latency_display: latency_ms.map(|ms| format!("{:.1}s", ms as f64 / 1000.0)),
            dissent: Some(draft.dissent),
            query: None,
        };
        room.contributions.push(ScopedItem {
            value: contribution,
            owner_only_principal_id: item_owner_scope.clone(),
        });

        events.push(PendingLiveEvent {
            event_id: live_event_id(
                item_owner_scope.is_some(),
                &room_tag,
                format!("ctb_{rev:04}_{}", idx + 1),
            ),
            event_type: "contribution.created".to_owned(),
            entity_id: ctb_id.clone(),
            entity_revision: 1,
            cause_kind: "submission".to_owned(),
            request_id: request_id.clone(),
            occurred_at: now_rfc3339.to_owned(),
            payload: json!({
                "contribution_id": ctb_id,
                "order": base_order,
                "author": author,
                "contribution_kind": "dispatch",
                "title": draft.title,
                "summary": draft.summary,
                "status": "filed",
                "stance": stance,
            }),
            owner_only_principal_id: item_owner_scope,
        });
    }

    // 3. ATLAS synthesis contribution
    base_order += 1;
    let atlas_ctb_id = format!("ctb_live_{scope_seg}{rev:04}_atlas");
    let atlas_author = agent_attribution(NightWireAgent::Atlas);
    contribution_ids.push(atlas_ctb_id.clone());
    room.contributions.push(ScopedItem {
        value: SnapshotContribution {
            contribution_id: atlas_ctb_id.clone(),
            room_id: room.room_id.clone(),
            order: base_order,
            author: atlas_author.clone(),
            kind: "synthesis".to_owned(),
            title: result.lede.headline.clone(),
            summary: result.lede.summary.clone(),
            body: result.lede.summary.clone(),
            status: "filed".to_owned(),
            stance: Some("neutral".to_owned()),
            revision: 1,
            created_at: now_rfc3339.to_owned(),
            evidence_ids: result.lede.citations.clone(),
            linked_contribution_ids: contribution_ids[..dispatches.len()].to_vec(),
            latency_ms: result
                .agent_receipts
                .iter()
                .find(|r| r.agent == NightWireAgent::Atlas)
                .map(|r| r.elapsed_ms),
            latency_display: None,
            dissent: Some(false),
            query: None,
        },
        owner_only_principal_id: briefing_owner_scope.clone(),
    });
    events.push(PendingLiveEvent {
        event_id: live_event_id(
            briefing_owner_scope.is_some(),
            &room_tag,
            format!("ctb_{rev:04}_atlas"),
        ),
        event_type: "contribution.created".to_owned(),
        entity_id: atlas_ctb_id.clone(),
        entity_revision: 1,
        cause_kind: "submission".to_owned(),
        request_id: request_id.clone(),
        occurred_at: now_rfc3339.to_owned(),
        payload: json!({
            "contribution_id": atlas_ctb_id,
            "order": base_order,
            "author": atlas_author,
            "contribution_kind": "synthesis",
            "title": result.lede.headline,
            "summary": result.lede.summary,
            "status": "filed",
            "stance": "neutral",
        }),
        owner_only_principal_id: briefing_owner_scope.clone(),
    });

    // 4. Versioned BriefingArtifact + VerdictArtifact + Live BookArtifact + Conflict-first LedgerArtifact
    let briefing_id = format!("brief_live_{scope_seg}{:04}", room.briefing_version);
    let verdict_id = format!("verdict_live_{scope_seg}{:04}", room.briefing_version);
    let ledger_id = format!("ledger_live_{scope_seg}{:04}", room.briefing_version);

    let briefing = BriefingArtifact {
        artifact_id: briefing_id.clone(),
        room_id: room.room_id.clone(),
        kind: "briefing".to_owned(),
        revision: room.briefing_version,
        created_at: now_rfc3339.to_owned(),
        title: result.lede.headline.clone(),
        lede: result.lede.summary.clone(),
        version: room.briefing_version,
        status: "current".to_owned(),
        supersedes: prior_briefing_id,
        contribution_ids,
        evidence_ids: result.lede.citations.clone(),
    };
    room.briefings.push(ScopedItem {
        value: briefing,
        owner_only_principal_id: briefing_owner_scope.clone(),
    });

    let dissent_items: Vec<DurableDissentItem> = result
        .dispatches
        .iter()
        .filter(|d| d.dissent)
        .enumerate()
        .map(|(idx, d)| DurableDissentItem {
            dissent_id: format!("dis_live_{:04}_{}", room.briefing_version, idx + 1),
            contributor: agent_attribution(d.agent),
            label: d.title.clone(),
            position: dispatch_stance_str(d.stance).to_owned(),
            rationale: d.summary.clone(),
            evidence_ids: d.citations.clone(),
        })
        .collect();

    let verdict = VerdictArtifact {
        artifact_id: verdict_id.clone(),
        room_id: room.room_id.clone(),
        kind: "verdict".to_owned(),
        revision: room.briefing_version,
        created_at: now_rfc3339.to_owned(),
        verdict: result.lede.verdict.clone(),
        verdict_code: result.lede.verdict_code.clone(),
        confidence_label: result.lede.confidence_label.clone(),
        dissent: dissent_items,
        status: "current".to_owned(),
        stance_label: Some(result.lede.verdict.clone()),
        move_summary: None,
        window_label: Some(result.mandate.horizon.short().to_owned()),
        foot_note: Some("Grounded live Night Wire synthesis (zero synthetic fallback).".to_owned()),
    };
    room.verdicts.push(ScopedItem {
        value: verdict,
        owner_only_principal_id: verdict_owner_scope,
    });

    // Live private book artifact is ALWAYS scoped to its portfolio owner (F-01, F-03).
    room.books.push(ScopedItem {
        value: book_artifact,
        owner_only_principal_id: Some(portfolio_owner.to_owned()),
    });

    let ledger_artifact = build_live_ledger_artifact(
        &ledger_id,
        &room.room_id,
        room.briefing_version,
        now_rfc3339,
        result,
    );
    room.ledgers.push(ScopedItem {
        value: ledger_artifact,
        owner_only_principal_id: None,
    });

    // 5. Merge evidence items preserving other principals' private portfolio evidence (F-01, F-03).
    let new_evidence = build_live_evidence_items(
        &room.room_id,
        bundle,
        portfolio_evidence_id,
        observations,
        now_rfc3339,
    );
    for item in new_evidence {
        if let Some(existing) = room.evidence.iter_mut().find(|e| {
            e.value.evidence_id == item.value.evidence_id
                && e.owner_only_principal_id == item.owner_only_principal_id
        }) {
            *existing = item;
        } else {
            room.evidence.push(item);
        }
    }

    events.push(PendingLiveEvent {
        event_id: live_event_id(
            briefing_owner_scope.is_some(),
            &room_tag,
            format!("brief_{:04}", room.briefing_version),
        ),
        event_type: "artifact.published".to_owned(),
        entity_id: briefing_id.clone(),
        entity_revision: room.briefing_version,
        cause_kind: "submission".to_owned(),
        request_id,
        occurred_at: now_rfc3339.to_owned(),
        payload: json!({
            "artifact_id": briefing_id,
            "artifact_kind": "briefing",
            "revision": room.briefing_version,
            "version": room.briefing_version,
            "status": "current",
        }),
        owner_only_principal_id: briefing_owner_scope,
    });

    let submission_result = SubmissionResult {
        submission_id,
        room_id: room.room_id.clone(),
        status: SubmissionStatus::Filed,
        scope_explanation: None,
        revision: rev,
        filing,
        dispatches,
        artifact_ids: vec![briefing_id, verdict_id, book_id, ledger_id],
        lede: Some(result.lede.summary.clone()),
        generated_at: now_rfc3339.to_owned(),
    };

    Ok((submission_result, events))
}

fn target_drift_status_label(actual_tenths: i64, target_pct: u8) -> &'static str {
    let target_tenths = i64::from(target_pct) * 10;
    if actual_tenths > target_tenths + 10 {
        "Overweight"
    } else if actual_tenths < target_tenths - 10 {
        "Underweight"
    } else {
        "On target"
    }
}

fn build_live_mandate_artifact(
    room_id: &str,
    default_room_id: &str,
    version: u64,
    mandate: MandateConfig,
    bundle: &StoredLivePortfolioBundle,
    created_at: &str,
) -> Result<MandateArtifact, FinanceError> {
    // Fail closed on finance calculation errors — never collapse Err into `within_cap` (F-09).
    let cap_eval = evaluate_cap_policy(&bundle.book.valued_portfolio, mandate.risk_band)?;
    let (cap_status, cap_detail) = match cap_eval.book_cap_status.as_ref() {
        Some(primary) => {
            let status = match primary.status {
                CapStatusKind::Over => "above_cap",
                CapStatusKind::Inside => "within_cap",
            };
            (status.to_owned(), primary.text.clone())
        }
        None => (
            "within_cap".to_owned(),
            "No single-name equity holdings subject to concentration cap.".to_owned(),
        ),
    };

    let target_mix = bundle
        .book
        .target_mix
        .map(|tm| tm.to_finance_target_mix())
        .unwrap_or_else(|| TargetMix::new(84, 15, 1).expect("default target mix"));
    let d = compute_portfolio_drift(&bundle.book.valued_portfolio, target_mix)?;

    // Compute status_label uniformly across Equity, Fixed Income, and Cash (F-10).
    let targets = vec![
        MandateTarget {
            target_id: "target_equity_live".to_owned(),
            label: "Equity".to_owned(),
            target_pct: f64::from(target_mix.equity_pct),
            target_display: format!("{}%", target_mix.equity_pct),
            status_label: target_drift_status_label(d.equity_tenths_pct, target_mix.equity_pct)
                .to_owned(),
            detail: format!(
                "{} actual vs {}.0% target ({}).",
                format_tenths_pct(d.equity_tenths_pct),
                target_mix.equity_pct,
                format_signed_pts(d.equity_drift_tenths_pct)
            ),
        },
        MandateTarget {
            target_id: "target_fi_live".to_owned(),
            label: "Fixed income".to_owned(),
            target_pct: f64::from(target_mix.fixed_income_pct),
            target_display: format!("{}%", target_mix.fixed_income_pct),
            status_label: target_drift_status_label(
                d.fixed_income_tenths_pct,
                target_mix.fixed_income_pct,
            )
            .to_owned(),
            detail: format!(
                "{} actual vs {}.0% target.",
                format_tenths_pct(d.fixed_income_tenths_pct),
                target_mix.fixed_income_pct
            ),
        },
        MandateTarget {
            target_id: "target_cash_live".to_owned(),
            label: "Cash".to_owned(),
            target_pct: f64::from(target_mix.cash_pct),
            target_display: format!("{}%", target_mix.cash_pct),
            status_label: target_drift_status_label(d.cash_tenths_pct, target_mix.cash_pct)
                .to_owned(),
            detail: format!(
                "{} actual vs {}.0% target.",
                format_tenths_pct(d.cash_tenths_pct),
                target_mix.cash_pct
            ),
        },
    ];

    let scope_seg = live_entity_scope_segment(room_id, default_room_id);
    Ok(MandateArtifact {
        artifact_id: format!("mandate_live_{scope_seg}{version:04}"),
        room_id: room_id.to_owned(),
        kind: "mandate".to_owned(),
        revision: version,
        created_at: created_at.to_owned(),
        mandate_text: format!(
            "{} live mandate with a {}% single-name equity cap over a {} {} horizon.",
            mandate.risk_band.label(),
            mandate.risk_band.cap_pct(),
            mandate.horizon.label(),
            mandate.coverage.label()
        ),
        risk_band: mandate.risk_band.value().to_owned(),
        cap: MandateCap {
            max_weight_pct: f64::from(mandate.risk_band.cap_pct()),
            cap_label: "Single-name cap".to_owned(),
            cap_status,
            cap_detail,
        },
        targets,
        status: "current".to_owned(),
        horizon: Some(mandate.horizon.value().to_owned()),
        coverage: Some(mandate.coverage.value().to_owned()),
        summary: Some(mandate.summary()),
        options: Some(MandateConfig::options()),
    })
}

fn build_live_book_artifact(
    artifact_id: &str,
    room_id: &str,
    revision: u64,
    created_at: &str,
    bundle: &StoredLivePortfolioBundle,
    risk_band: RiskBand,
) -> Result<BookArtifact, FinanceError> {
    let cap_eval = evaluate_cap_policy(&bundle.book.valued_portfolio, risk_band)?;
    let cap_pct = f64::from(risk_band.cap_pct());
    let positions: Vec<BookPosition> = bundle
        .book
        .valued_portfolio
        .holdings
        .iter()
        .enumerate()
        .map(|(idx, h)| {
            let mut flags = Vec::new();
            if h.cap_eligible && h.weight_pct > cap_pct + 0.05 {
                flags.push("cap".to_owned());
            }
            BookPosition {
                position_id: format!("pos_live_{:03}", idx + 1),
                symbol: h.symbol.clone(),
                name: h.name.clone(),
                weight_pct: h.weight_pct,
                weight_display: h.weight_display.clone(),
                market_value: h.market_value,
                market_value_display: h.market_value_display.clone(),
                status_label: if flags.is_empty() {
                    "Within cap".to_owned()
                } else {
                    "Over cap".to_owned()
                },
                last_price: h.last_price,
                last_display: h.last_display.clone(),
                change_pct: h.change_pct,
                change_display: h.change_display.clone(),
                cap_eligible: h.cap_eligible,
                flags,
            }
        })
        .collect();

    let cap_status = cap_eval.book_cap_status.map(|p| BookCapStatusArtifact {
        status: match p.status {
            CapStatusKind::Over => "over".to_owned(),
            CapStatusKind::Inside => "inside".to_owned(),
        },
        text: p.text,
        symbol: Some(p.symbol),
        weight_pct: Some(p.weight_pct),
        cap_pct: Some(f64::from(p.cap_pct)),
        over_pts: Some(p.over_pts),
    });

    Ok(BookArtifact {
        artifact_id: artifact_id.to_owned(),
        room_id: room_id.to_owned(),
        kind: "book".to_owned(),
        revision,
        created_at: created_at.to_owned(),
        as_of: bundle.record.as_of.clone(),
        positions,
        totals: BookTotals {
            market_value: bundle.record.total_market_value,
            market_value_display: bundle.record.total_market_value_display.clone(),
            position_count: bundle.record.holding_count,
        },
        warnings: bundle.record.warnings.clone(),
        status: "current".to_owned(),
        cap_status,
        target_mix_display: bundle.record.target_mix.as_ref().map(|t| t.display.clone()),
    })
}

fn build_live_ledger_artifact(
    artifact_id: &str,
    room_id: &str,
    revision: u64,
    created_at: &str,
    result: &LiveNightWireResult,
) -> LedgerArtifact {
    let provenance_entries: Vec<ProvenanceLedgerEntry> = result
        .conflict_ledger
        .ledger
        .provenance_entries
        .iter()
        .map(|entry| ProvenanceLedgerEntry {
            entry_id: entry.entry_id.clone(),
            tag: entry.tag.clone(),
            text: entry.text.clone(),
            status: provenance_status_str(entry.status).to_owned(),
            recorded_at: entry.recorded_at.clone(),
            evidence_ids: entry.evidence_ids.clone(),
        })
        .collect();

    LedgerArtifact {
        artifact_id: artifact_id.to_owned(),
        room_id: room_id.to_owned(),
        kind: "ledger".to_owned(),
        revision,
        created_at: created_at.to_owned(),
        entries: Vec::new(),
        status: "current".to_owned(),
        source_count: Some(result.conflict_ledger.ledger.source_count as usize),
        conflict_count: Some(result.conflict_ledger.conflicts.len()),
        provenance_entries: Some(provenance_entries),
        note: Some(result.conflict_ledger.ledger.note.clone()),
    }
}

fn build_live_evidence_items(
    room_id: &str,
    bundle: &StoredLivePortfolioBundle,
    portfolio_evidence_id: &str,
    observations: &LiveObservationBatch,
    now_rfc3339: &str,
) -> Vec<ScopedItem<LiveEvidenceItem>> {
    let mut items = Vec::new();
    // Private local portfolio evidence is strictly scoped to its owning principal (F-01, F-03).
    items.push(ScopedItem {
        value: LiveEvidenceItem {
            evidence_id: portfolio_evidence_id.to_owned(),
            room_id: room_id.to_owned(),
            source_name: "Local Portfolio Store (Read-Only)".to_owned(),
            source_kind: "portfolio".to_owned(),
            title: bundle.record.account_label.clone(),
            locator: format!("local://portfolio/{}", bundle.record.import_id),
            excerpt: format!(
                "{} holdings valued as of {} ({}).",
                bundle.record.holding_count, bundle.record.as_of, bundle.record.currency
            ),
            observation_time: bundle.record.imported_at.clone(),
            retrieved_at: now_rfc3339.to_owned(),
            freshness_status: Some(EvidenceFreshnessStatus::Fresh),
            cache_status: Some(EvidenceCacheStatus::NotApplicable),
            provider_id: Some("local_portfolio".to_owned()),
            conflict_group_id: None,
        },
        owner_only_principal_id: Some(bundle.record.owner_principal_id.clone()),
    });

    for q in &observations.quotes {
        items.push(ScopedItem {
            value: LiveEvidenceItem {
                evidence_id: q.evidence_id.clone(),
                room_id: room_id.to_owned(),
                source_name: q.source_name.clone(),
                source_kind: "market_data".to_owned(),
                title: format!("Live market quote ({})", q.provider_id),
                locator: q.locator.clone(),
                excerpt: q
                    .diagnostic_summary
                    .clone()
                    .unwrap_or_else(|| "Verified read-only market quote observation.".to_owned()),
                observation_time: q
                    .observation_time
                    .unwrap_or(q.retrieved_at)
                    .to_rfc3339_opts(SecondsFormat::Secs, true),
                retrieved_at: q.retrieved_at.to_rfc3339_opts(SecondsFormat::Secs, true),
                freshness_status: Some(q.freshness_status),
                cache_status: Some(q.cache_status),
                provider_id: Some(q.provider_id.clone()),
                conflict_group_id: None,
            },
            owner_only_principal_id: None,
        });
    }
    for m in &observations.macro_series {
        items.push(ScopedItem {
            value: LiveEvidenceItem {
                evidence_id: m.evidence_id.clone(),
                room_id: room_id.to_owned(),
                source_name: m.source_name.clone(),
                source_kind: "market_data".to_owned(),
                title: format!("Live macro series ({})", m.provider_id),
                locator: m.locator.clone(),
                excerpt: m
                    .diagnostic_summary
                    .clone()
                    .unwrap_or_else(|| "Verified read-only FRED macro observation.".to_owned()),
                observation_time: m
                    .observation_time
                    .unwrap_or(m.retrieved_at)
                    .to_rfc3339_opts(SecondsFormat::Secs, true),
                retrieved_at: m.retrieved_at.to_rfc3339_opts(SecondsFormat::Secs, true),
                freshness_status: Some(m.freshness_status),
                cache_status: Some(m.cache_status),
                provider_id: Some(m.provider_id.clone()),
                conflict_group_id: None,
            },
            owner_only_principal_id: None,
        });
    }
    for f in &observations.sec_filings {
        items.push(ScopedItem {
            value: LiveEvidenceItem {
                evidence_id: f.evidence_id.clone(),
                room_id: room_id.to_owned(),
                source_name: f.source_name.clone(),
                source_kind: "filing".to_owned(),
                title: format!("Live SEC filing ({})", f.provider_id),
                locator: f.locator.clone(),
                excerpt: f.diagnostic_summary.clone().unwrap_or_else(|| {
                    "Verified read-only SEC EDGAR filing observation.".to_owned()
                }),
                observation_time: f
                    .observation_time
                    .unwrap_or(f.retrieved_at)
                    .to_rfc3339_opts(SecondsFormat::Secs, true),
                retrieved_at: f.retrieved_at.to_rfc3339_opts(SecondsFormat::Secs, true),
                freshness_status: Some(f.freshness_status),
                cache_status: Some(f.cache_status),
                provider_id: Some(f.provider_id.clone()),
                conflict_group_id: None,
            },
            owner_only_principal_id: None,
        });
    }
    for c in &observations.consensus_estimates {
        items.push(ScopedItem {
            value: LiveEvidenceItem {
                evidence_id: c.evidence_id.clone(),
                room_id: room_id.to_owned(),
                source_name: c.source_name.clone(),
                source_kind: "filing".to_owned(),
                title: format!("Live consensus estimate ({})", c.provider_id),
                locator: c.locator.clone(),
                excerpt: c
                    .diagnostic_summary
                    .clone()
                    .unwrap_or_else(|| "Verified read-only consensus observation.".to_owned()),
                observation_time: c
                    .observation_time
                    .unwrap_or(c.retrieved_at)
                    .to_rfc3339_opts(SecondsFormat::Secs, true),
                retrieved_at: c.retrieved_at.to_rfc3339_opts(SecondsFormat::Secs, true),
                freshness_status: Some(c.freshness_status),
                cache_status: Some(c.cache_status),
                provider_id: Some(c.provider_id.clone()),
                conflict_group_id: None,
            },
            owner_only_principal_id: None,
        });
    }
    items
}

fn dispatch_stance_str(stance: DispatchStance) -> &'static str {
    match stance {
        DispatchStance::Supports => "supports",
        DispatchStance::Challenges => "challenges",
        DispatchStance::Neutral => "neutral",
    }
}

fn provenance_status_str(status: ProvenanceStatus) -> &'static str {
    match status {
        ProvenanceStatus::Ok => "ok",
        ProvenanceStatus::Flag => "flag",
        ProvenanceStatus::Warn => "warn",
    }
}

fn agent_attribution(agent: NightWireAgent) -> PrincipalAttribution {
    match agent {
        NightWireAgent::Atlas => PrincipalAttribution {
            principal_id: "prn_atlas_bot".to_owned(),
            kind: "bot".to_owned(),
            display_name: "ATLAS".to_owned(),
            handle: Some("@atlas".to_owned()),
        },
        NightWireAgent::Mara => PrincipalAttribution {
            principal_id: "prn_mara_bot".to_owned(),
            kind: "bot".to_owned(),
            display_name: "MARA".to_owned(),
            handle: Some("@mara".to_owned()),
        },
        NightWireAgent::Vigil => PrincipalAttribution {
            principal_id: "prn_vigil_bot".to_owned(),
            kind: "bot".to_owned(),
            display_name: "VIGIL".to_owned(),
            handle: Some("@vigil".to_owned()),
        },
        NightWireAgent::Quill => PrincipalAttribution {
            principal_id: "prn_quill_bot".to_owned(),
            kind: "bot".to_owned(),
            display_name: "QUILL".to_owned(),
            handle: Some("@quill".to_owned()),
        },
        NightWireAgent::Ledger => PrincipalAttribution {
            principal_id: "prn_ledger_bot".to_owned(),
            kind: "bot".to_owned(),
            display_name: "LEDGER".to_owned(),
            handle: Some("@ledger".to_owned()),
        },
    }
}

fn build_human_principal(principal_id: &str, display_name: &str) -> Result<Principal, ()> {
    let pid = PrincipalId::parse(principal_id).map_err(|_| ())?;
    Principal::new(pid, PrincipalKind::Human, display_name).map_err(|_| ())
}

fn parse_decimal_cursor(raw: &str) -> Result<i64, ()> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(());
    }
    raw.parse::<i64>().map_err(|_| ())
}

fn compute_submission_fingerprint(
    actor_id: &str,
    room_id: &str,
    req: &SubmissionRequest,
) -> String {
    let payload = json!({
        "version": "terminalq-live-submission-v2",
        "actor_id": actor_id,
        "room_id": room_id,
        "prompt": req.prompt,
        "expected_revision": expected_revision_fingerprint_value(req.expected_revision),
        "starter_id": req.starter_id.as_deref(),
        "addressed_principal_ids": req.addressed_principal_ids.as_deref(),
    });
    let bytes = serde_json::to_vec(&payload).unwrap_or_default();
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    format!("{:x}", hasher.finalize())
}

fn compute_mandate_fingerprint(
    actor_id: &str,
    room_id: &str,
    req: &MandateUpdateRequest,
) -> String {
    let payload = json!({
        "version": "terminalq-live-mandate-v2",
        "actor_id": actor_id,
        "room_id": room_id,
        "risk_band": req.risk_band.as_deref(),
        "horizon": req.horizon.as_deref(),
        "coverage": req.coverage.as_deref(),
        "expected_revision": expected_revision_fingerprint_value(req.expected_revision),
    });
    let bytes = serde_json::to_vec(&payload).unwrap_or_default();
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    format!("{:x}", hasher.finalize())
}

fn submission_validation_problem(
    instance: &str,
    error: crate::submission::SubmissionRequestError,
) -> Response {
    use crate::submission::SubmissionRequestError;
    let field_error = match error {
        SubmissionRequestError::PromptLength => ProblemFieldError::sanitized(
            "prompt",
            "invalid_length",
            "Required value is missing or outside accepted bounds.",
        ),
        SubmissionRequestError::IdempotencyKey => ProblemFieldError::sanitized(
            "idempotency_key",
            "invalid_format",
            "Required value is missing or outside accepted bounds.",
        ),
        SubmissionRequestError::StarterIdFormat => ProblemFieldError::sanitized(
            "starter_id",
            "invalid_identifier",
            "Starter identifier format is invalid.",
        ),
        SubmissionRequestError::StarterIdUnknown => ProblemFieldError::sanitized(
            "starter_id",
            "unknown_starter",
            "Starter identifier is not recognized for this room.",
        ),
        SubmissionRequestError::AddressedPrincipalFormat => ProblemFieldError::sanitized(
            "addressed_principal_ids",
            "invalid_identifier",
            "Addressed principal identifier format is invalid.",
        ),
        SubmissionRequestError::AddressedPrincipalDuplicate => ProblemFieldError::sanitized(
            "addressed_principal_ids",
            "duplicate_items",
            "Addressed principal identifiers must be unique.",
        ),
        SubmissionRequestError::AddressedPrincipalUnknown => ProblemFieldError::sanitized(
            "addressed_principal_ids",
            "unknown_principal",
            "Addressed principal identifier is not a recognized specialist.",
        ),
    };
    let mut resp = ProblemDetails::validation(instance, vec![field_error]).into_response();
    apply_no_store_headers(&mut resp);
    resp
}

fn submission_conflict_no_store(instance: &str, code: &'static str) -> Response {
    let mut resp = routes::problem(
        StatusCode::CONFLICT,
        "https://terminalq.local/problems/submission-conflict",
        "Conflict",
        "The submission could not be accepted because of a conflict.",
        code,
        instance,
    );
    apply_no_store_headers(&mut resp);
    resp
}

fn mandate_conflict_no_store(code: MandateConflictCode, instance: &str) -> Response {
    let mut resp = mandate_conflict_response(code, instance);
    apply_no_store_headers(&mut resp);
    resp
}

fn unavailable_no_store(instance: &str) -> Response {
    let mut resp = ProblemDetails::unavailable(instance).into_response();
    apply_no_store_headers(&mut resp);
    resp
}

fn live_event_id(owner_only: bool, room_tag: &str, suffix: String) -> String {
    if owner_only {
        format!("{LIVE_OWNER_ONLY_EVENT_ID_PREFIX}{room_tag}_{suffix}")
    } else {
        format!("evt_live_{room_tag}_{suffix}")
    }
}

fn live_room_event_tag(room_id: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(room_id.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(16);
    for byte in &digest[..8] {
        use std::fmt::Write;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn internal_no_store(instance: &str) -> Response {
    let mut resp = ProblemDetails::internal(instance).into_response();
    apply_no_store_headers(&mut resp);
    resp
}
