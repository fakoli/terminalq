//! Authenticated `/api/v1/portfolio/imports`, `/api/v1/portfolio/imports/latest`,
//! `/api/v1/live/providers/status`, `Health.live_providers` synthesis, and durable
//! `portfolio.imported` SSE emission (`terminalq-07-live-intelligence:T708`).
//!
//! Enforces strict mode and storage isolation:
//! - In `--mode live`: validates CSV/JSON books via `terminalq-live` +
//!   `terminalq-finance`, persists into the isolated `live/` SQLite store via
//!   `LivePortfolioStore` linked to an owner-scoped read-only `ServiceBinding`
//!   (`auto_granted_bot_count: 0`, `vault_ref` only), enforces principal-scoped
//!   `idempotency_key`, optimistic concurrency, and `409 PortfolioImportConflictProblem`,
//!   and atomically persists durable metadata-only `portfolio.imported` SSE frames.
//! - In `--mode synthetic`: live storage and outbound HTTP adapters remain
//!   inactive; `POST /api/v1/portfolio/imports` fails closed with HTTP `409`
//!   `PortfolioImportConflictProblem` (`mode_conflict`), `GET .../latest` returns
//!   `404`, and `GET /api/v1/live/providers/status` reports `mode: "synthetic"`
//!   with all providers `unconfigured` and zero network calls.
//! - Enforces `cookieAuth`, loopback `Host`/`Origin`, spoof-header rejection,
//!   strict duplicate-key JSON rejection (`400`, never `422`), `Cache-Control:
//!   no-store`, and `X-Content-Type-Options: nosniff`.

#![forbid(unsafe_code)]

use crate::auth::{AuthState, Session};
use crate::config::{AppConfig, Mode};
use crate::errors::{
    CACHE_CONTROL_NO_STORE, ForbiddenCode, NotFoundCode, PROBLEM_MEDIA_TYPE, ProblemDetails,
    ProblemFieldError, sanitize_problem_instance,
};
use crate::health::LiveDependencies;
use crate::policy_guard::{
    apply_no_store_headers, extract_client_supplied_principals, policy_denial_to_response,
    validate_request_host_and_origin,
};
use crate::routes;
use crate::submission::{
    ExpectedRevision, INVALID_REVISION_MARKER, is_contract_identifier, valid_idempotency_key,
};
use axum::Router;
use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::de::{DeserializeOwned, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use sqlx::{Row, Sqlite, SqlitePool, Transaction};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime};
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::ids::{IdempotencyKey, Revision};
use terminalq_domain::policy::{
    CallerIdentity, CallerResolutionInput, OperationKind, PolicyMode, PolicyService, PrincipalRole,
    ProtectedSurface, ResolvedCaller,
};
use terminalq_domain::room::RoomId;
use terminalq_finance::{AssetClass, CapStatusKind, RiskBand, format_tenths_pct};
use terminalq_live::adapters::{
    LiveProviderEndpointKind, LiveProviderKind, LiveProviderStatus, ProviderAuth,
};
use terminalq_live::cache::RevocationBus as LiveCacheRevocationBus;
use terminalq_live::fx::{
    DEFAULT_FRED_FX_OBSERVATIONS_PATH, FredFxRateProvider, FxRateProvider, is_supported_fx_currency,
};
use terminalq_live::http_client::{BoundedHttpClient, HttpClientConfig};
use terminalq_live::live_adapters::{LiveObservationAdaptersConfig, OptInLiveObservationSource};
use terminalq_live::live_policy::{
    DEFAULT_LOOPBACK_PROBE_TIMEOUT, probe_loopback_endpoint as canonical_probe_loopback_endpoint,
};
use terminalq_live::portfolio_ingest::{
    IngestError, PortfolioIngestFormat, PortfolioIngestOptions, ValidatedPortfolioBook,
    ValidatedTargetMix, parse_portfolio_json, parse_portfolio_json_with_fx, parse_rfc4180_csv,
};
use terminalq_live::portfolio_store::{
    ImportPortfolioRequest, LIVE_PORTFOLIO_ROOM_ID, LivePortfolioStore, LivePortfolioStoreError,
    PersistedPortfolioImportRecord, PortfolioImportOptions,
};
use terminalq_live::provider_health::{
    LiveOperatingMode, LiveProvidersStatus, ProviderHealthInput, ProviderHealthSummary,
    build_live_providers_status, evaluate_live_providers,
};
use terminalq_live::watchlist_ingest::{ValidatedWatchlist, WatchlistEntry};
use terminalq_runtime::revocation_bus::{
    AccountRef, RevocationBus as RuntimeRevocationBus, ServiceBindingRegistration,
};
use terminalq_store::idempotency::RequestFingerprint;
use terminalq_store::service_bindings::{
    ConnectServiceBindingRequest, ServiceBindingError, ServiceBindingStore,
    ServiceConnectionStatus, ServiceProviderKind, VaultStatus,
};
use tokio::sync::mpsc;
use tokio::time::Instant;

pub const PORTFOLIO_IMPORTS_PATH: &str = "/api/v1/portfolio/imports";
pub const PORTFOLIO_IMPORTS_LATEST_PATH: &str = "/api/v1/portfolio/imports/latest";
pub const LIVE_PROVIDERS_STATUS_PATH: &str = "/api/v1/live/providers/status";

/// Maximum HTTP JSON request body accepted for `POST /api/v1/portfolio/imports`
/// (accommodates 256 KiB `holdings_csv` plus JSON envelope overhead).
pub const MAX_PORTFOLIO_IMPORT_BODY_BYTES: usize = 512 * 1024;
/// Maximum UTF-8 byte length accepted for `holdings_csv` (contracts/openapi.yaml).
pub const MAX_HOLDINGS_CSV_BYTES: usize = 256 * 1024;
const MAX_HOLDINGS_COUNT: usize = 500;
const MAX_WATCHLIST_COUNT: usize = 200;
const LIVE_SSE_SUBSCRIBER_QUEUE_BOUND: usize = 64;
const LIVE_SSE_SUBSCRIBER_CAP: usize = 1_024;
const LIVE_SSE_REPLAY_EVENT_CAP: usize = 10_000;
const LIVE_SSE_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);

/// Frozen OpenAPI constants for `PortfolioImportConflictProblem` (HTTP 409).
pub const PROBLEM_SAFE_TYPE_PORTFOLIO_IMPORT_CONFLICT: &str =
    "https://terminalq.local/problems/portfolio-import-conflict";
pub const PROBLEM_SAFE_TITLE_PORTFOLIO_IMPORT_CONFLICT: &str = "Conflict";
pub const PROBLEM_SAFE_DETAIL_PORTFOLIO_IMPORT_CONFLICT: &str =
    "The portfolio import could not be completed because of a conflict.";

/// Machine-readable RFC 9457 conflict codes for `PortfolioImportConflictProblem` (HTTP 409).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PortfolioImportConflictCode {
    ConflictingIdempotencyKey,
    StaleRevision,
    ModeConflict,
    BindingRevoked,
}

impl PortfolioImportConflictCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ConflictingIdempotencyKey => "conflicting_idempotency_key",
            Self::StaleRevision => "stale_revision",
            Self::ModeConflict => "mode_conflict",
            Self::BindingRevoked => "binding_revoked",
        }
    }
}

/// Exact RFC 9457 `409 PortfolioImportConflictProblem` payload matching `contracts/openapi.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortfolioImportConflictProblem {
    #[serde(rename = "type")]
    pub problem_type: String,
    pub title: String,
    pub status: u16,
    pub detail: String,
    pub code: PortfolioImportConflictCode,
    pub instance: String,
}

impl PortfolioImportConflictProblem {
    pub fn new(code: PortfolioImportConflictCode, instance: impl Into<String>) -> Self {
        Self {
            problem_type: PROBLEM_SAFE_TYPE_PORTFOLIO_IMPORT_CONFLICT.to_owned(),
            title: PROBLEM_SAFE_TITLE_PORTFOLIO_IMPORT_CONFLICT.to_owned(),
            status: StatusCode::CONFLICT.as_u16(),
            detail: PROBLEM_SAFE_DETAIL_PORTFOLIO_IMPORT_CONFLICT.to_owned(),
            code,
            instance: sanitize_problem_instance(&instance.into()),
        }
    }
}

/// Serializes an exact RFC 9457 `409 PortfolioImportConflictProblem` response
/// with `application/problem+json`, `Cache-Control: no-store`, and `nosniff`.
pub fn portfolio_import_conflict_response(
    code: PortfolioImportConflictCode,
    instance: &str,
) -> Response {
    let problem = PortfolioImportConflictProblem::new(code, instance);
    let Ok(body) = serde_json::to_vec(&problem) else {
        let mut resp = routes::internal_problem(instance);
        apply_no_store_headers(&mut resp);
        return resp;
    };
    let mut response = (StatusCode::CONFLICT, body).into_response();
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static(PROBLEM_MEDIA_TYPE));
    response.headers_mut().insert(
        CACHE_CONTROL,
        HeaderValue::from_static(CACHE_CONTROL_NO_STORE),
    );
    apply_no_store_headers(&mut response);
    response
}

// ============================================================================
// Wire request / response schemas matching contracts/openapi.yaml
// ============================================================================

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct PortfolioHoldingWireInput {
    symbol: String,
    name: String,
    asset_class: String,
    quantity: f64,
    market_value: f64,
    currency: String,
    #[serde(default)]
    cost_basis: Option<f64>,
    #[serde(default)]
    sector: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct PortfolioTargetMixWireInput {
    equity_pct: f64,
    fixed_income_pct: f64,
    cash_pct: f64,
    #[serde(default)]
    single_name_cap_pct: Option<f64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct PortfolioWatchlistWireInput {
    symbol: String,
    label: String,
    #[serde(default)]
    note: Option<String>,
}

const INVALID_SOURCE_FORMAT_MARKER: &str = "source_format must be json or csv";
const INVALID_HOLDINGS_MARKER: &str = "holdings must be an array when present";
const INVALID_HOLDINGS_CSV_MARKER: &str = "holdings_csv must be a string when present";
const INVALID_TARGET_MIX_MARKER: &str = "target_mix must be an object when present";
const INVALID_WATCHLIST_MARKER: &str = "watchlist must be an array when present";
const INVALID_IDEMPOTENCY_KEY_MARKER: &str = "idempotency_key must be a string when present";

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct PortfolioImportWireRequest {
    #[serde(deserialize_with = "deserialize_source_format")]
    source_format: PortfolioIngestFormat,
    account_label: String,
    as_of: String,
    currency: String,
    #[serde(default, deserialize_with = "deserialize_non_null_holdings")]
    holdings: Option<Vec<PortfolioHoldingWireInput>>,
    #[serde(default, deserialize_with = "deserialize_non_null_holdings_csv")]
    holdings_csv: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_target_mix")]
    target_mix: Option<PortfolioTargetMixWireInput>,
    #[serde(default, deserialize_with = "deserialize_non_null_watchlist")]
    watchlist: Option<Vec<PortfolioWatchlistWireInput>>,
    #[serde(default)]
    room_id: Option<String>,
    #[serde(default)]
    provider_binding_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_nullable_revision")]
    expected_revision: Option<ExpectedRevision>,
    #[serde(default, deserialize_with = "deserialize_non_null_idempotency_key")]
    idempotency_key: Option<String>,
}

fn deserialize_source_format<'de, D>(deserializer: D) -> Result<PortfolioIngestFormat, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)
        .map_err(|_| serde::de::Error::custom(INVALID_SOURCE_FORMAT_MARKER))?;
    match raw.as_str() {
        "json" => Ok(PortfolioIngestFormat::Json),
        "csv" => Ok(PortfolioIngestFormat::Csv),
        _ => Err(serde::de::Error::custom(INVALID_SOURCE_FORMAT_MARKER)),
    }
}

fn deserialize_non_null_holdings<'de, D>(
    deserializer: D,
) -> Result<Option<Vec<PortfolioHoldingWireInput>>, D::Error>
where
    D: Deserializer<'de>,
{
    Vec::<PortfolioHoldingWireInput>::deserialize(deserializer)
        .map(Some)
        .map_err(|_| serde::de::Error::custom(INVALID_HOLDINGS_MARKER))
}

fn deserialize_non_null_holdings_csv<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    String::deserialize(deserializer)
        .map(Some)
        .map_err(|_| serde::de::Error::custom(INVALID_HOLDINGS_CSV_MARKER))
}

fn deserialize_non_null_target_mix<'de, D>(
    deserializer: D,
) -> Result<Option<PortfolioTargetMixWireInput>, D::Error>
where
    D: Deserializer<'de>,
{
    PortfolioTargetMixWireInput::deserialize(deserializer)
        .map(Some)
        .map_err(|_| serde::de::Error::custom(INVALID_TARGET_MIX_MARKER))
}

fn deserialize_non_null_watchlist<'de, D>(
    deserializer: D,
) -> Result<Option<Vec<PortfolioWatchlistWireInput>>, D::Error>
where
    D: Deserializer<'de>,
{
    Vec::<PortfolioWatchlistWireInput>::deserialize(deserializer)
        .map(Some)
        .map_err(|_| serde::de::Error::custom(INVALID_WATCHLIST_MARKER))
}

fn deserialize_non_null_idempotency_key<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    String::deserialize(deserializer)
        .map(Some)
        .map_err(|_| serde::de::Error::custom(INVALID_IDEMPOTENCY_KEY_MARKER))
}

fn deserialize_nullable_revision<'de, D>(
    deserializer: D,
) -> Result<Option<ExpectedRevision>, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = Box::<serde_json::value::RawValue>::deserialize(deserializer)?;
    let trimmed = raw.get().trim();
    if trimmed == "null" {
        return Ok(None);
    }
    let parsed: Option<u64> = parse_non_negative_integer_literal(trimmed);
    match parsed {
        Some(value) => Ok(Some(ExpectedRevision::FitsU64(value))),
        None if is_large_non_negative_integer_literal(trimmed) => {
            Ok(Some(ExpectedRevision::AboveU64))
        }
        None => Err(serde::de::Error::custom(INVALID_REVISION_MARKER)),
    }
}

fn parse_non_negative_integer_literal(literal: &str) -> Option<u64> {
    if literal.is_empty() || !literal.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if literal.len() > 1 && literal.starts_with('0') {
        return None;
    }
    literal.parse::<u64>().ok()
}

fn is_large_non_negative_integer_literal(literal: &str) -> bool {
    !literal.is_empty()
        && literal.bytes().all(|b| b.is_ascii_digit())
        && !(literal.len() > 1 && literal.starts_with('0'))
        && literal.parse::<u64>().is_err()
}

/// Wire target mix summary matching `components.schemas.PortfolioTargetMixSummary`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortfolioTargetMixSummary {
    pub equity_pct: f64,
    pub fixed_income_pct: f64,
    pub cash_pct: f64,
    pub total_pct: f64,
    pub single_name_cap_pct: Option<f64>,
    pub display: String,
}

/// Wire book cap status matching `components.schemas.BookCapStatus`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortfolioBookCapStatus {
    pub status: String,
    pub text: String,
    pub symbol: Option<String>,
    pub weight_pct: Option<f64>,
    pub cap_pct: Option<f64>,
    pub over_pts: Option<f64>,
}

/// Wire imported holding matching `components.schemas.PortfolioImportedHolding`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortfolioImportedHolding {
    pub symbol: String,
    pub name: String,
    pub asset_class: String,
    pub cap_eligible: bool,
    pub quantity: f64,
    pub market_value: f64,
    pub market_value_display: String,
    pub weight_pct: f64,
    pub weight_display: String,
    pub currency: String,
    pub cost_basis: Option<f64>,
    pub sector: Option<String>,
    pub flags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_currency: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_market_value: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fx_rate_applied: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fx_as_of: Option<String>,
}

/// Wire portfolio import record matching `components.schemas.PortfolioImportRecord`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortfolioImportRecord {
    pub import_id: String,
    pub owner_principal_id: String,
    pub provider_binding_id: String,
    pub vault_ref: String,
    pub mode: String,
    pub source_format: PortfolioIngestFormat,
    pub account_label: String,
    pub as_of: String,
    pub currency: String,
    pub revision: u64,
    pub content_sha256: String,
    pub holding_count: usize,
    pub cap_eligible_count: usize,
    pub watchlist_count: usize,
    pub total_market_value: f64,
    pub total_market_value_display: String,
    pub read_only: bool,
    pub auto_granted_bot_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_mix: Option<PortfolioTargetMixSummary>,
    pub cap_status: PortfolioBookCapStatus,
    pub holdings: Vec<PortfolioImportedHolding>,
    pub watchlist_symbols: Vec<String>,
    pub warnings: Vec<String>,
    pub imported_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_replayed: Option<bool>,
}

/// Committed live portfolio bundle holding both the wire record and the
/// authoritative `ValidatedPortfolioBook` used by live Night Wire orchestration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredLivePortfolioBundle {
    pub record: PortfolioImportRecord,
    pub book: ValidatedPortfolioBook,
}

// ============================================================================
// Durable Live SSE Event Log & Hub (portfolio.imported + live Night Wire events)
// ============================================================================

/// One complete live SSE frame matching `contracts/events.yaml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveSseFrame {
    pub id: Option<i64>,
    pub event: String,
    pub data: serde_json::Value,
}

impl LiveSseFrame {
    pub fn encode(&self) -> String {
        let data = serde_json::to_string(&self.data).expect("live SSE frame JSON is serializable");
        match self.id {
            Some(id) => format!("id: {id}\nevent: {}\ndata: {data}\n\n", self.event),
            None => format!("event: {}\ndata: {data}\n\n", self.event),
        }
    }

    pub fn reset(room_id: &RoomId, reason: &'static str) -> Self {
        Self {
            id: None,
            event: "reset".to_owned(),
            data: serde_json::json!({
                "required": true,
                "reason": reason,
                "snapshot_url": format!("/api/v1/rooms/{}/snapshot", room_id.as_str()),
            }),
        }
    }

    pub fn heartbeat(room_id: &RoomId, at: DateTime<Utc>) -> Self {
        Self {
            id: None,
            event: "heartbeat".to_owned(),
            data: serde_json::json!({
                "at": at.to_rfc3339_opts(SecondsFormat::Secs, true),
                "room_id": room_id.as_str(),
            }),
        }
    }
}

/// Frame staged inside an active SQLite transaction to be broadcast only after commit.
#[derive(Debug, Clone)]
pub(crate) struct StagedLiveBroadcast {
    pub room_id: String,
    pub seq: i64,
    pub frame: LiveSseFrame,
    pub owner_only_principal_id: Option<String>,
}

const LIVE_RESET_NONE: u8 = 0;
const LIVE_RESET_QUEUE_OVERFLOW: u8 = 1;
const LIVE_RESET_AUTH_CHANGED: u8 = 2;

#[derive(Debug, Clone)]
enum LiveSubMessage {
    Frame(LiveSseFrame),
    SkipPrivateSeq(i64),
}

struct LiveSubscriber {
    room_id: String,
    principal_id: String,
    sender: mpsc::Sender<LiveSubMessage>,
    reset_signal: Arc<AtomicU8>,
}

#[derive(Default)]
struct LiveSseHubInner {
    next_id: u64,
    subscribers: HashMap<u64, LiveSubscriber>,
}

/// Durable live SSE event log stored in an isolated sidecar SQLite WAL file
/// (keeping `live/store.sqlite3` 100% compatible with `terminalq-store::open_local`).
#[derive(Clone)]
pub struct LiveEventLog {
    pool: SqlitePool,
    hub: Arc<Mutex<LiveSseHubInner>>,
    heartbeat_interval: Duration,
    clock: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>,
}

impl fmt::Debug for LiveEventLog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LiveEventLog")
            .field("heartbeat_interval", &self.heartbeat_interval)
            .finish_non_exhaustive()
    }
}

impl LiveEventLog {
    /// Opens or creates the isolated live event sidecar SQLite database with
    /// `0600` private permissions on Unix.
    pub async fn open(path: &Path) -> Result<Self, sqlx::Error> {
        let pool = open_private_sidecar_sqlite(path).await?;
        init_sidecar_tables(&pool).await?;
        Self::from_pool(pool).await
    }

    /// Creates an isolated live event log over an initialized SQLite pool.
    pub async fn from_pool(pool: SqlitePool) -> Result<Self, sqlx::Error> {
        init_sidecar_tables(&pool).await?;
        Ok(Self {
            pool,
            hub: Arc::new(Mutex::new(LiveSseHubInner::default())),
            heartbeat_interval: LIVE_SSE_HEARTBEAT_INTERVAL,
            clock: Arc::new(|| DateTime::<Utc>::from(SystemTime::now())),
        })
    }

    pub fn with_clock(mut self, clock: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>) -> Self {
        self.clock = clock;
        self
    }

    /// Inserts one durable event inside an existing `BEGIN IMMEDIATE` transaction
    /// and returns a staged broadcast envelope to emit strictly after `tx.commit()`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn append_in_tx(
        tx: &mut Transaction<'_, Sqlite>,
        room_id: &str,
        event_id: &str,
        event_type: &str,
        entity_id: &str,
        entity_revision: u64,
        cause_kind: &str,
        actor_principal_id: &str,
        request_id: &str,
        occurred_at: &str,
        payload: &serde_json::Value,
        owner_only_principal_id: Option<&str>,
    ) -> Result<StagedLiveBroadcast, sqlx::Error> {
        let payload_json = serde_json::to_string(payload).unwrap_or_else(|_| "{}".to_owned());
        let current_seq: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(room_seq), 0) FROM live_durable_events WHERE room_id = ?",
        )
        .bind(room_id)
        .fetch_one(&mut **tx)
        .await?;
        let next_seq = current_seq.saturating_add(1);
        let entity_rev_i64 = i64::try_from(entity_revision.max(1)).unwrap_or(i64::MAX);
        sqlx::query(
            "INSERT INTO live_durable_events (
                room_id, room_seq, event_id, event_type, entity_id, entity_revision,
                cause_kind, actor_principal_id, request_id, occurred_at, payload_json,
                owner_only_principal_id
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(room_id)
        .bind(next_seq)
        .bind(event_id)
        .bind(event_type)
        .bind(entity_id)
        .bind(entity_rev_i64)
        .bind(cause_kind)
        .bind(actor_principal_id)
        .bind(request_id)
        .bind(occurred_at)
        .bind(&payload_json)
        .bind(owner_only_principal_id)
        .execute(&mut **tx)
        .await?;

        let frame = LiveSseFrame {
            id: Some(next_seq),
            event: event_type.to_owned(),
            data: serde_json::json!({
                "event_id": event_id,
                "room_id": room_id,
                "room_seq": next_seq,
                "event_type": event_type,
                "entity_id": entity_id,
                "entity_revision": entity_revision.max(1),
                "cause": {
                    "kind": cause_kind,
                    "actor_principal_id": actor_principal_id,
                    "request_id": request_id,
                },
                "occurred_at": occurred_at,
                "payload": payload,
            }),
        };

        Ok(StagedLiveBroadcast {
            room_id: room_id.to_owned(),
            seq: next_seq,
            frame,
            owner_only_principal_id: owner_only_principal_id.map(ToOwned::to_owned),
        })
    }

    /// Publishes staged frames after their owning SQLite transaction committed.
    pub(crate) fn publish_committed_batch(&self, batch: &[StagedLiveBroadcast]) {
        for item in batch {
            self.broadcast(
                &item.room_id,
                item.seq,
                &item.frame,
                item.owner_only_principal_id.as_deref(),
            );
        }
    }

    /// Atomically appends a durable event with monotonic `room_seq` and
    /// broadcasts the encoded SSE frame to authorized live subscribers.
    #[allow(clippy::too_many_arguments)]
    pub async fn append_and_publish(
        &self,
        room_id: &str,
        event_id: &str,
        event_type: &str,
        entity_id: &str,
        entity_revision: u64,
        cause_kind: &str,
        actor_principal_id: &str,
        request_id: &str,
        occurred_at: &str,
        payload: &serde_json::Value,
        owner_only_principal_id: Option<&str>,
    ) -> Result<LiveSseFrame, sqlx::Error> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let staged = Self::append_in_tx(
            &mut tx,
            room_id,
            event_id,
            event_type,
            entity_id,
            entity_revision,
            cause_kind,
            actor_principal_id,
            request_id,
            occurred_at,
            payload,
            owner_only_principal_id,
        )
        .await?;
        tx.commit().await?;
        self.broadcast(
            &staged.room_id,
            staged.seq,
            &staged.frame,
            staged.owner_only_principal_id.as_deref(),
        );
        Ok(staged.frame)
    }

    /// Idempotently appends a durable event keyed by `event_id`: if `event_id`
    /// already exists in `live_durable_events`, returns `(existing_frame, false)`
    /// without duplicating the row or re-broadcasting; otherwise inserts,
    /// commits, broadcasts, and returns `(frame, true)` (`F-03`).
    #[allow(clippy::too_many_arguments)]
    pub async fn append_and_publish_idempotent(
        &self,
        room_id: &str,
        event_id: &str,
        event_type: &str,
        entity_id: &str,
        entity_revision: u64,
        cause_kind: &str,
        actor_principal_id: &str,
        request_id: &str,
        occurred_at: &str,
        payload: &serde_json::Value,
        owner_only_principal_id: Option<&str>,
    ) -> Result<(LiveSseFrame, bool), sqlx::Error> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let existing = sqlx::query(
            "SELECT room_id, room_seq, event_id, event_type, entity_id, entity_revision,
                    cause_kind, actor_principal_id, request_id, occurred_at, payload_json
             FROM live_durable_events
             WHERE event_id = ?",
        )
        .bind(event_id)
        .fetch_optional(&mut *tx)
        .await?;

        if let Some(row) = existing {
            let stored_room_id: String = row.try_get("room_id")?;
            let seq: i64 = row.try_get("room_seq")?;
            let stored_event_id: String = row.try_get("event_id")?;
            let stored_event_type: String = row.try_get("event_type")?;
            let stored_entity_id: String = row.try_get("entity_id")?;
            let stored_entity_rev: i64 = row.try_get("entity_revision")?;
            let stored_cause_kind: String = row.try_get("cause_kind")?;
            let stored_actor_id: String = row.try_get("actor_principal_id")?;
            let stored_request_id: String = row.try_get("request_id")?;
            let stored_occurred_at: String = row.try_get("occurred_at")?;
            let stored_payload_json: String = row.try_get("payload_json")?;
            let stored_payload: serde_json::Value = serde_json::from_str(&stored_payload_json)
                .unwrap_or_else(|_| serde_json::json!({}));
            tx.commit().await?;
            return Ok((
                LiveSseFrame {
                    id: Some(seq),
                    event: stored_event_type.clone(),
                    data: serde_json::json!({
                        "event_id": stored_event_id,
                        "room_id": stored_room_id,
                        "room_seq": seq,
                        "event_type": stored_event_type,
                        "entity_id": stored_entity_id,
                        "entity_revision": stored_entity_rev,
                        "cause": {
                            "kind": stored_cause_kind,
                            "actor_principal_id": stored_actor_id,
                            "request_id": stored_request_id,
                        },
                        "occurred_at": stored_occurred_at,
                        "payload": stored_payload,
                    }),
                },
                false,
            ));
        }

        let staged = Self::append_in_tx(
            &mut tx,
            room_id,
            event_id,
            event_type,
            entity_id,
            entity_revision,
            cause_kind,
            actor_principal_id,
            request_id,
            occurred_at,
            payload,
            owner_only_principal_id,
        )
        .await?;
        tx.commit().await?;
        self.broadcast(
            &staged.room_id,
            staged.seq,
            &staged.frame,
            staged.owner_only_principal_id.as_deref(),
        );
        Ok((staged.frame, true))
    }

    fn broadcast(
        &self,
        room_id: &str,
        seq: i64,
        frame: &LiveSseFrame,
        owner_only_principal_id: Option<&str>,
    ) {
        let Ok(mut inner) = self.hub.lock() else {
            return;
        };
        inner.subscribers.retain(|_, sub| {
            if sub.room_id != room_id {
                return true;
            }
            if let Some(required_owner) = owner_only_principal_id {
                if sub.principal_id != required_owner {
                    return match sub.sender.try_send(LiveSubMessage::SkipPrivateSeq(seq)) {
                        Ok(()) => true,
                        Err(mpsc::error::TrySendError::Full(_)) => {
                            sub.reset_signal
                                .store(LIVE_RESET_QUEUE_OVERFLOW, Ordering::Release);
                            false
                        }
                        Err(mpsc::error::TrySendError::Closed(_)) => false,
                    };
                }
            }
            match sub.sender.try_send(LiveSubMessage::Frame(frame.clone())) {
                Ok(()) => true,
                Err(mpsc::error::TrySendError::Full(_)) => {
                    sub.reset_signal
                        .store(LIVE_RESET_QUEUE_OVERFLOW, Ordering::Release);
                    false
                }
                Err(mpsc::error::TrySendError::Closed(_)) => false,
            }
        });
    }

    /// Signals `reset (reason: authorization_changed)` to active subscribers in `room_id`.
    pub fn signal_authorization_changed(&self, room_id: &str, principal_id: &str) {
        let Ok(mut inner) = self.hub.lock() else {
            return;
        };
        inner.subscribers.retain(|_, sub| {
            if sub.room_id == room_id && sub.principal_id == principal_id {
                sub.reset_signal
                    .store(LIVE_RESET_AUTH_CHANGED, Ordering::Release);
                false
            } else {
                true
            }
        });
    }

    /// Returns the latest committed `room_seq` for `room_id` (or `0` if none).
    pub async fn latest_sequence(&self, room_id: &str) -> Result<i64, sqlx::Error> {
        let seq: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(room_seq), 0) FROM live_durable_events WHERE room_id = ?",
        )
        .bind(room_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(seq)
    }

    /// Opens an authorized live SSE stream with ordered `Last-Event-ID` replay.
    pub async fn subscribe(
        &self,
        principal_id: &PrincipalId,
        room_id: &RoomId,
        after_sequence: Option<i64>,
    ) -> Result<LiveEventStream, sqlx::Error> {
        let (sub_id, receiver, reset_signal) = {
            let mut inner = self.hub.lock().map_err(|_| sqlx::Error::PoolClosed)?;
            if inner.subscribers.len() >= LIVE_SSE_SUBSCRIBER_CAP {
                return Err(sqlx::Error::PoolTimedOut);
            }
            let (sender, receiver) = mpsc::channel(LIVE_SSE_SUBSCRIBER_QUEUE_BOUND);
            let reset_signal = Arc::new(AtomicU8::new(LIVE_RESET_NONE));
            let id = inner.next_id;
            inner.next_id = inner.next_id.wrapping_add(1);
            inner.subscribers.insert(
                id,
                LiveSubscriber {
                    room_id: room_id.as_str().to_owned(),
                    principal_id: principal_id.as_str().to_owned(),
                    sender,
                    reset_signal: Arc::clone(&reset_signal),
                },
            );
            (id, receiver, reset_signal)
        };

        let latest_seq = self.latest_sequence(room_id.as_str()).await?;
        if let Some(cursor) = after_sequence {
            if cursor > latest_seq {
                self.unregister(sub_id);
                return Ok(LiveEventStream::terminal_reset(
                    room_id.clone(),
                    "sequence_gap",
                    self.heartbeat_interval,
                    Arc::clone(&self.clock),
                ));
            }
        }

        let start_after = after_sequence.unwrap_or(0);
        let rows = sqlx::query(
            "SELECT room_seq, event_id, event_type, entity_id, entity_revision,
                    cause_kind, actor_principal_id, request_id, occurred_at,
                    payload_json, owner_only_principal_id
             FROM live_durable_events
             WHERE room_id = ? AND room_seq > ?
             ORDER BY room_seq ASC
             LIMIT ?",
        )
        .bind(room_id.as_str())
        .bind(start_after)
        .bind((LIVE_SSE_REPLAY_EVENT_CAP + 1) as i64)
        .fetch_all(&self.pool)
        .await?;

        if rows.len() > LIVE_SSE_REPLAY_EVENT_CAP {
            self.unregister(sub_id);
            return Ok(LiveEventStream::terminal_reset(
                room_id.clone(),
                "replay_expired",
                self.heartbeat_interval,
                Arc::clone(&self.clock),
            ));
        }

        let mut initial = VecDeque::new();
        let mut last_seq = start_after;
        for row in rows {
            let seq: i64 = row.try_get("room_seq")?;
            let owner_only: Option<String> = row.try_get("owner_only_principal_id")?;
            last_seq = seq;
            if let Some(required_owner) = owner_only.as_deref() {
                if required_owner != principal_id.as_str() {
                    continue;
                }
            }
            let event_id: String = row.try_get("event_id")?;
            let event_type: String = row.try_get("event_type")?;
            let entity_id: String = row.try_get("entity_id")?;
            let entity_revision: i64 = row.try_get("entity_revision")?;
            let cause_kind: String = row.try_get("cause_kind")?;
            let actor_principal_id: String = row.try_get("actor_principal_id")?;
            let request_id: String = row.try_get("request_id")?;
            let occurred_at: String = row.try_get("occurred_at")?;
            let payload_json: String = row.try_get("payload_json")?;
            let payload: serde_json::Value =
                serde_json::from_str(&payload_json).unwrap_or_else(|_| serde_json::json!({}));

            initial.push_back(LiveSseFrame {
                id: Some(seq),
                event: event_type.clone(),
                data: serde_json::json!({
                    "event_id": event_id,
                    "room_id": room_id.as_str(),
                    "room_seq": seq,
                    "event_type": event_type,
                    "entity_id": entity_id,
                    "entity_revision": entity_revision,
                    "cause": {
                        "kind": cause_kind,
                        "actor_principal_id": actor_principal_id,
                        "request_id": request_id,
                    },
                    "occurred_at": occurred_at,
                    "payload": payload,
                }),
            });
        }

        Ok(LiveEventStream {
            room_id: room_id.clone(),
            initial,
            close_after_initial: false,
            closed: false,
            last_seq,
            receiver,
            reset_signal,
            sub_id: Some(sub_id),
            hub: Arc::clone(&self.hub),
            heartbeat_interval: self.heartbeat_interval,
            next_heartbeat: Instant::now() + self.heartbeat_interval,
            clock: Arc::clone(&self.clock),
        })
    }

    fn unregister(&self, sub_id: u64) {
        if let Ok(mut inner) = self.hub.lock() {
            inner.subscribers.remove(&sub_id);
        }
    }
}

/// Active live room SSE stream with replay, live delivery, heartbeats, and reset frames.
pub struct LiveEventStream {
    room_id: RoomId,
    initial: VecDeque<LiveSseFrame>,
    close_after_initial: bool,
    closed: bool,
    last_seq: i64,
    receiver: mpsc::Receiver<LiveSubMessage>,
    reset_signal: Arc<AtomicU8>,
    sub_id: Option<u64>,
    hub: Arc<Mutex<LiveSseHubInner>>,
    heartbeat_interval: Duration,
    next_heartbeat: Instant,
    clock: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>,
}

impl LiveEventStream {
    fn terminal_reset(
        room_id: RoomId,
        reason: &'static str,
        heartbeat_interval: Duration,
        clock: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>,
    ) -> Self {
        let (_tx, receiver) = mpsc::channel(1);
        Self {
            initial: VecDeque::from([LiveSseFrame::reset(&room_id, reason)]),
            room_id,
            close_after_initial: true,
            closed: false,
            last_seq: 0,
            receiver,
            reset_signal: Arc::new(AtomicU8::new(LIVE_RESET_NONE)),
            sub_id: None,
            hub: Arc::new(Mutex::new(LiveSseHubInner::default())),
            heartbeat_interval,
            next_heartbeat: Instant::now() + heartbeat_interval,
            clock,
        }
    }

    pub async fn next_frame(&mut self) -> Option<LiveSseFrame> {
        loop {
            if self.closed {
                return None;
            }
            if let Some(reason) = self.take_reset_reason() {
                self.close();
                return Some(LiveSseFrame::reset(&self.room_id, reason));
            }
            if let Some(frame) = self.initial.pop_front() {
                if self.close_after_initial && self.initial.is_empty() {
                    self.close();
                }
                return Some(frame);
            }
            if Instant::now() >= self.next_heartbeat {
                self.next_heartbeat = Instant::now() + self.heartbeat_interval;
                return Some(LiveSseFrame::heartbeat(&self.room_id, (self.clock)()));
            }
            tokio::select! {
                biased;
                () = tokio::time::sleep_until(self.next_heartbeat) => {
                    self.next_heartbeat = Instant::now() + self.heartbeat_interval;
                    return Some(LiveSseFrame::heartbeat(&self.room_id, (self.clock)()));
                }
                msg = self.receiver.recv() => {
                    if let Some(reason) = self.take_reset_reason() {
                        self.close();
                        return Some(LiveSseFrame::reset(&self.room_id, reason));
                    }
                    match msg {
                        None => {
                            self.close();
                            return None;
                        }
                        Some(LiveSubMessage::SkipPrivateSeq(seq)) => {
                            if seq > self.last_seq {
                                self.last_seq = seq;
                            }
                            continue;
                        }
                        Some(LiveSubMessage::Frame(frame)) => {
                            if let Some(id) = frame.id {
                                if id <= self.last_seq {
                                    continue;
                                }
                                self.last_seq = id;
                            }
                            return Some(frame);
                        }
                    }
                }
            }
        }
    }

    fn take_reset_reason(&self) -> Option<&'static str> {
        match self.reset_signal.swap(LIVE_RESET_NONE, Ordering::AcqRel) {
            LIVE_RESET_QUEUE_OVERFLOW => Some("queue_overflow"),
            LIVE_RESET_AUTH_CHANGED => Some("authorization_changed"),
            _ => None,
        }
    }

    fn close(&mut self) {
        self.closed = true;
        if let Some(id) = self.sub_id.take() {
            if let Ok(mut inner) = self.hub.lock() {
                inner.subscribers.remove(&id);
            }
        }
    }
}

impl Drop for LiveEventStream {
    fn drop(&mut self) {
        self.close();
    }
}

// ============================================================================
// Live Provider Registry & Health Synthesis
// ============================================================================

/// Thread-safe registry of live read-only provider observation signals and
/// conflict counts shared between `GET /api/v1/live/providers/status` and
/// `Health.live_providers`.
#[derive(Debug, Default, Clone)]
pub struct LiveProviderRegistry {
    inner: Arc<RwLock<LiveProviderRegistryState>>,
}

#[derive(Debug, Default, Clone)]
struct LiveProviderRegistryState {
    overrides: BTreeMap<String, ProviderHealthInput>,
    provider_conflict_counts: BTreeMap<String, u32>,
    total_conflict_count: u32,
}

impl LiveProviderRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers or updates the credential-free health input for an external
    /// read-only provider (`market_quotes`, `fred_macro`, `sec_edgar`, etc.).
    pub fn upsert_provider(&self, input: ProviderHealthInput) {
        if let Ok(mut state) = self.inner.write() {
            state.overrides.insert(input.provider_id.clone(), input);
        }
    }

    /// Updates active cross-provider conflict counts derived from the latest
    /// `ConflictLedgerReport`.
    pub fn set_conflict_counts(&self, total: u32, per_provider: BTreeMap<String, u32>) {
        if let Ok(mut state) = self.inner.write() {
            state.total_conflict_count = total;
            state.provider_conflict_counts = per_provider;
        }
    }

    fn snapshot(&self) -> LiveProviderRegistryState {
        self.inner
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }
}

/// Evaluates canonical loopback (`127.0.0.1`) reachability for `local_anvil`
/// using the shared `terminalq-live` loopback validator (`TQ-130`).
pub(crate) fn probe_loopback_endpoint(endpoint: &str) -> Result<bool, &'static str> {
    canonical_probe_loopback_endpoint(endpoint, DEFAULT_LOOPBACK_PROBE_TIMEOUT)
        .map_err(|_| "local_anvil_non_loopback")
}

/// Loads opt-in `[live]` and `[live.providers.*]` adapter settings from
/// `home/live/config.toml` (and safe non-secret endpoint env overrides) strictly
/// behind `opt_in == true`. Never inspects or stores `*_API_KEY` environment
/// variables.
pub fn load_live_adapters_config(
    config: &AppConfig,
    opt_in: bool,
) -> LiveObservationAdaptersConfig {
    if config.mode != Mode::Live || !opt_in {
        return LiveObservationAdaptersConfig::disabled();
    }
    let mut out = LiveObservationAdaptersConfig {
        opt_in: true,
        ..LiveObservationAdaptersConfig::default()
    };

    let mut fred_explicitly_disabled = false;
    let mut bls_explicitly_disabled = false;
    let mut bea_explicitly_disabled = false;
    let mut eia_explicitly_disabled = false;
    let toml_path = config.live_root.join("config.toml");
    if let Ok(contents) = std::fs::read_to_string(&toml_path) {
        if let Ok(root) = contents.parse::<toml::Value>() {
            if let Some(live_table) = root.get("live").and_then(toml::Value::as_table) {
                if let Some(model) = live_table
                    .get("model_id")
                    .and_then(toml::Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    out.model_id = Some(model.to_owned());
                }
                if let Some(allow) = live_table
                    .get("allow_loopback_http")
                    .and_then(toml::Value::as_bool)
                {
                    out.allow_loopback_http = allow;
                }
                if let Some(providers) = live_table.get("providers").and_then(toml::Value::as_table)
                {
                    if let Some(mq) = providers
                        .get("market_quotes")
                        .and_then(toml::Value::as_table)
                    {
                        let enabled = mq
                            .get("enabled")
                            .and_then(toml::Value::as_bool)
                            .unwrap_or(true);
                        if enabled {
                            out.market_quotes_base_url = mq
                                .get("base_url")
                                .and_then(toml::Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(ToOwned::to_owned);
                        }
                    }
                    if let Some(fred) = providers.get("fred_macro").and_then(toml::Value::as_table)
                    {
                        let enabled = fred
                            .get("enabled")
                            .and_then(toml::Value::as_bool)
                            .unwrap_or(true);
                        if enabled {
                            out.fred_base_url = fred
                                .get("base_url")
                                .and_then(toml::Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(ToOwned::to_owned);
                            if let Some(series) = fred.get("series").and_then(toml::Value::as_array)
                            {
                                out.fred_series = series
                                    .iter()
                                    .filter_map(toml::Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(ToOwned::to_owned)
                                    .collect();
                            }
                        } else {
                            fred_explicitly_disabled = true;
                        }
                    }
                    if let Some(sec) = providers.get("sec_edgar").and_then(toml::Value::as_table) {
                        let enabled = sec
                            .get("enabled")
                            .and_then(toml::Value::as_bool)
                            .unwrap_or(true);
                        if enabled {
                            out.sec_edgar_base_url = sec
                                .get("base_url")
                                .and_then(toml::Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(ToOwned::to_owned);
                        }
                    }
                    bls_explicitly_disabled = providers
                        .get("bls")
                        .and_then(toml::Value::as_table)
                        .and_then(|t| t.get("enabled"))
                        .and_then(toml::Value::as_bool)
                        == Some(false);
                    bea_explicitly_disabled = providers
                        .get("bea")
                        .and_then(toml::Value::as_table)
                        .and_then(|t| t.get("enabled"))
                        .and_then(toml::Value::as_bool)
                        == Some(false);
                    eia_explicitly_disabled = providers
                        .get("eia")
                        .and_then(toml::Value::as_table)
                        .and_then(|t| t.get("enabled"))
                        .and_then(toml::Value::as_bool)
                        == Some(false);
                }
            }
        }
    }

    if out.market_quotes_base_url.is_none() {
        out.market_quotes_base_url = std::env::var("TERMINALQ_LIVE_QUOTES_URL")
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty());
    }
    let raw_fred_url = std::env::var("TERMINALQ_LIVE_FRED_URL").ok();
    let raw_fred_key_path = std::env::var_os("TERMINALQ_FRED_KEY_FILE");
    apply_fred_env_overrides(
        &mut out,
        fred_explicitly_disabled,
        raw_fred_url.as_deref(),
        raw_fred_key_path.as_deref().map(Path::new),
    );
    let raw_bls_key_path = std::env::var_os("TERMINALQ_BLS_KEY_FILE");
    let raw_bea_key_path = std::env::var_os("TERMINALQ_BEA_KEY_FILE");
    let raw_eia_key_path = std::env::var_os("TERMINALQ_EIA_KEY_FILE");
    apply_gov_macro_key_overrides(
        &mut out,
        bls_explicitly_disabled,
        bea_explicitly_disabled,
        eia_explicitly_disabled,
        raw_bls_key_path.as_deref().map(Path::new),
        raw_bea_key_path.as_deref().map(Path::new),
        raw_eia_key_path.as_deref().map(Path::new),
    );
    if out.sec_edgar_base_url.is_none() {
        out.sec_edgar_base_url = std::env::var("TERMINALQ_LIVE_SEC_URL")
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty());
    }

    if !out.allow_loopback_http {
        out.allow_loopback_http = [
            out.market_quotes_base_url.as_deref(),
            out.fred_base_url.as_deref(),
            out.sec_edgar_base_url.as_deref(),
        ]
        .iter()
        .flatten()
        .any(|url| url.starts_with("http://127.0.0.1:"));
    }

    out
}

fn apply_fred_env_overrides(
    out: &mut LiveObservationAdaptersConfig,
    fred_explicitly_disabled: bool,
    raw_fred_url: Option<&str>,
    raw_fred_key_path: Option<&Path>,
) {
    if fred_explicitly_disabled {
        out.fred_base_url = None;
        out.fred_auth = ProviderAuth::None;
        return;
    }
    if out.fred_base_url.is_none() {
        out.fred_base_url = raw_fred_url
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(ToOwned::to_owned);
    }
    if let Some(key_path) = raw_fred_key_path {
        match load_query_param_auth_from_path(key_path, "api_key") {
            Ok(auth) => {
                out.fred_auth = auth;
                if out.fred_base_url.is_none() {
                    out.fred_base_url = Some("https://api.stlouisfed.org".to_owned());
                }
            }
            Err(_) => {
                // Fail closed: an invalid/unreadable key file must never fall back
                // to unauthenticated requests.
                out.fred_auth = ProviderAuth::None;
                out.fred_base_url = None;
            }
        }
    }
}

fn apply_gov_macro_key_overrides(
    out: &mut LiveObservationAdaptersConfig,
    bls_explicitly_disabled: bool,
    bea_explicitly_disabled: bool,
    eia_explicitly_disabled: bool,
    raw_bls_key_path: Option<&Path>,
    raw_bea_key_path: Option<&Path>,
    raw_eia_key_path: Option<&Path>,
) {
    if bls_explicitly_disabled {
        out.bls_disabled = true;
        out.bls_auth = ProviderAuth::None;
    } else if let Some(key_path) = raw_bls_key_path {
        match load_query_param_auth_from_path(key_path, "registrationkey") {
            Ok(auth) => {
                out.bls_disabled = false;
                out.bls_auth = auth;
            }
            Err(_) => {
                // Fail closed: an invalid/unreadable key file must never fall back
                // to keyless BLS requests.
                out.bls_disabled = true;
                out.bls_auth = ProviderAuth::None;
            }
        }
    } else {
        out.bls_disabled = false;
        out.bls_auth = ProviderAuth::None;
    }
    out.bea_auth = if bea_explicitly_disabled {
        ProviderAuth::None
    } else {
        raw_bea_key_path
            .and_then(|p| load_query_param_auth_from_path(p, "UserID").ok())
            .unwrap_or(ProviderAuth::None)
    };
    out.eia_auth = if eia_explicitly_disabled {
        ProviderAuth::None
    } else {
        raw_eia_key_path
            .and_then(|p| load_query_param_auth_from_path(p, "api_key").ok())
            .unwrap_or(ProviderAuth::None)
    };
}

fn load_query_param_auth_from_path(
    path: &Path,
    param_name: &str,
) -> Result<ProviderAuth, &'static str> {
    let value = crate::router_access::read_private_secret(path)?;
    Ok(ProviderAuth::QueryParam {
        name: param_name.to_owned(),
        value,
    })
}

#[cfg(test)]
fn load_fred_auth_from_path(path: &Path) -> Result<ProviderAuth, &'static str> {
    load_query_param_auth_from_path(path, "api_key")
}

fn build_default_provider_inputs(
    mode: Mode,
    live_deps: &LiveDependencies,
    adapters_config: &LiveObservationAdaptersConfig,
    latest_portfolio: Option<&PortfolioImportRecord>,
    registry: &LiveProviderRegistryState,
    now: DateTime<Utc>,
) -> Vec<ProviderHealthInput> {
    let mut inputs = Vec::with_capacity(5);

    // 1. Local Portfolio Store
    let local_portfolio = if mode == Mode::Live {
        if let Some(record) = latest_portfolio {
            let mut input = ProviderHealthInput::configured(
                "local_portfolio",
                LiveProviderKind::LocalPortfolio,
                "Local Portfolio Store (Read-Only)",
                LiveProviderEndpointKind::LocalStore,
            );
            input.provider_binding_id = Some(record.provider_binding_id.clone());
            input.vault_ref = Some(record.vault_ref.clone());
            let ts = DateTime::parse_from_rfc3339(&record.imported_at)
                .map(|dt| dt.with_timezone(&Utc))
                .unwrap_or(now);
            input.last_observation_at = Some(ts);
            input.last_success_at = Some(ts);
            input
        } else {
            let mut input = ProviderHealthInput::unconfigured(
                "local_portfolio",
                LiveProviderKind::LocalPortfolio,
                "Local Portfolio Store (Read-Only)",
                LiveProviderEndpointKind::LocalStore,
            );
            input.probe_error_code = Some("portfolio_unconfigured".to_owned());
            input
        }
    } else {
        let mut input = ProviderHealthInput::unconfigured(
            "local_portfolio",
            LiveProviderKind::LocalPortfolio,
            "Local Portfolio Store (Read-Only)",
            LiveProviderEndpointKind::LocalStore,
        );
        input.probe_error_code = Some("synthetic_mode_inactive".to_owned());
        input
    };
    inputs.push(local_portfolio);

    // 2-4. External read-only financial adapters (inactive/unconfigured in synthetic mode)
    let defaults = [
        (
            "market_quotes",
            LiveProviderKind::MarketQuotes,
            "Market Quotes & 1Y OHLCV",
        ),
        (
            "fred_macro",
            LiveProviderKind::MacroFred,
            "FRED Macro Series (DGS10/DFF/DTWEXBGS)",
        ),
        (
            "sec_edgar",
            LiveProviderKind::SecEdgar,
            "SEC EDGAR Filings & Consensus",
        ),
    ];
    for (id, kind, display_name) in defaults {
        if mode == Mode::Live {
            if let Some(overridden) = registry.overrides.get(id) {
                inputs.push(overridden.clone());
                continue;
            }
            if id == "fred_macro"
                && adapters_config.opt_in
                && adapters_config.fred_base_url.is_some()
            {
                inputs.push(ProviderHealthInput::configured(
                    id,
                    kind,
                    display_name,
                    LiveProviderEndpointKind::ExternalReadonly,
                ));
                continue;
            }
        }
        let mut input = ProviderHealthInput::unconfigured(
            id,
            kind,
            display_name,
            LiveProviderEndpointKind::ExternalReadonly,
        );
        input.probe_error_code = Some(if mode == Mode::Synthetic {
            "synthetic_mode_inactive".to_owned()
        } else {
            "provider_unconfigured".to_owned()
        });
        inputs.push(input);
    }

    // 5. Local Anvil Router (127.0.0.1 loopback only; zero probes in synthetic mode)
    let local_anvil = if mode == Mode::Synthetic {
        let mut input = ProviderHealthInput::unconfigured(
            "local_anvil",
            LiveProviderKind::LocalAnvil,
            "Local Anvil Router (127.0.0.1)",
            LiveProviderEndpointKind::LoopbackLocal,
        );
        input.probe_error_code = Some("synthetic_mode_inactive".to_owned());
        input
    } else if let Some(overridden) = registry.overrides.get("local_anvil") {
        overridden.clone()
    } else {
        let endpoint = live_deps
            .endpoint
            .as_deref()
            .filter(|v| !v.trim().is_empty());
        match (live_deps.opt_in, endpoint) {
            (true, Some(ep)) => match probe_loopback_endpoint(ep) {
                Ok(true) => {
                    let mut input = ProviderHealthInput::configured(
                        "local_anvil",
                        LiveProviderKind::LocalAnvil,
                        "Local Anvil Router (127.0.0.1)",
                        LiveProviderEndpointKind::LoopbackLocal,
                    );
                    input.last_observation_at = Some(now);
                    input.last_success_at = Some(now);
                    input
                }
                Ok(false) => {
                    let mut input = ProviderHealthInput::configured(
                        "local_anvil",
                        LiveProviderKind::LocalAnvil,
                        "Local Anvil Router (127.0.0.1)",
                        LiveProviderEndpointKind::LoopbackLocal,
                    );
                    input.unreachable = true;
                    input.probe_error_code = Some("local_anvil_unreachable".to_owned());
                    input
                }
                Err(code) => {
                    let mut input = ProviderHealthInput::unconfigured(
                        "local_anvil",
                        LiveProviderKind::LocalAnvil,
                        "Local Anvil Router (127.0.0.1)",
                        LiveProviderEndpointKind::LoopbackLocal,
                    );
                    input.probe_error_code = Some(code.to_owned());
                    input
                }
            },
            _ => {
                let mut input = ProviderHealthInput::unconfigured(
                    "local_anvil",
                    LiveProviderKind::LocalAnvil,
                    "Local Anvil Router (127.0.0.1)",
                    LiveProviderEndpointKind::LoopbackLocal,
                );
                input.probe_error_code = Some("local_anvil_unconfigured".to_owned());
                input
            }
        }
    };
    inputs.push(local_anvil);

    inputs
}

// ============================================================================
// Live Portfolio Persistence & Route Service
// ============================================================================

/// Isolated live-mode portfolio ingestion and provider-status service.
#[derive(Clone)]
pub struct LivePortfolioService {
    mode: Mode,
    live_store_path: PathBuf,
    sidecar_db_path: PathBuf,
    disclosure_consumption_db_path: PathBuf,
    live_deps: LiveDependencies,
    adapters_config: LiveObservationAdaptersConfig,
    fx_provider: Option<Arc<dyn FxRateProvider>>,
    registry: LiveProviderRegistry,
    events: Arc<tokio::sync::OnceCell<LiveEventLog>>,
    sidecar_pool: Arc<tokio::sync::OnceCell<SqlitePool>>,
    import_lock: Arc<tokio::sync::Mutex<()>>,
    revocation_bus: Arc<RuntimeRevocationBus>,
    cache_revocation_bus: Arc<LiveCacheRevocationBus>,
    clock: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>,
    authorized_rooms: Arc<RwLock<HashMap<String, HashSet<String>>>>,
    room_owners: Arc<RwLock<HashMap<String, String>>>,
}

impl fmt::Debug for LivePortfolioService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LivePortfolioService")
            .field("mode", &self.mode)
            .field("live_store_path", &self.live_store_path)
            .finish_non_exhaustive()
    }
}

impl LivePortfolioService {
    /// Creates a mode-isolated live portfolio service rooted at `config.live_root`.
    ///
    /// In `Mode::Synthetic`, no live database or network connection is ever opened.
    pub fn from_config(config: &AppConfig, live_deps: LiveDependencies) -> Self {
        let mut owners = HashMap::new();
        owners.insert(
            LIVE_PORTFOLIO_ROOM_ID.to_owned(),
            crate::auth::LOCAL_OWNER_PRINCIPAL_ID.to_owned(),
        );
        let adapters_config = load_live_adapters_config(config, live_deps.opt_in);
        let registry = LiveProviderRegistry::new();
        let cache_revocation_bus = LiveCacheRevocationBus::new();
        let clock: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync> =
            Arc::new(|| DateTime::<Utc>::from(SystemTime::now()));
        if config.mode == Mode::Live && adapters_config.opt_in {
            let source = OptInLiveObservationSource::new(
                adapters_config.clone(),
                Arc::clone(&cache_revocation_bus),
            );
            for input in source.configured_provider_health_inputs((clock)()) {
                registry.upsert_provider(input);
            }
        }
        Self {
            mode: config.mode,
            live_store_path: config.live_root.join("store.sqlite3"),
            sidecar_db_path: config
                .live_root
                .join("data")
                .join("live_intelligence.sqlite3"),
            disclosure_consumption_db_path: config
                .live_root
                .join("data")
                .join("live_disclosure_consumptions.sqlite3"),
            live_deps,
            adapters_config,
            fx_provider: None,
            registry,
            events: Arc::new(tokio::sync::OnceCell::new()),
            sidecar_pool: Arc::new(tokio::sync::OnceCell::new()),
            import_lock: Arc::new(tokio::sync::Mutex::new(())),
            revocation_bus: RuntimeRevocationBus::new(),
            cache_revocation_bus,
            clock,
            authorized_rooms: Arc::new(RwLock::new(HashMap::new())),
            room_owners: Arc::new(RwLock::new(owners)),
        }
    }

    pub fn with_registry(mut self, registry: LiveProviderRegistry) -> Self {
        self.registry = registry;
        self
    }

    /// Injects an explicit deterministic [`FxRateProvider`] (e.g.,
    /// `StaticSyntheticFxProvider` for offline/fixture FX tests or a preloaded
    /// `FredFxRateProvider`).
    pub fn with_fx_provider(mut self, provider: Arc<dyn FxRateProvider>) -> Self {
        self.fx_provider = Some(provider);
        self
    }

    /// Overrides the opt-in live adapter configuration and refreshes configured
    /// provider readiness entries in the registry.
    pub fn with_adapters_config(mut self, adapters_config: LiveObservationAdaptersConfig) -> Self {
        if self.mode == Mode::Live && adapters_config.opt_in {
            let source = OptInLiveObservationSource::new(
                adapters_config.clone(),
                Arc::clone(&self.cache_revocation_bus),
            );
            for input in source.configured_provider_health_inputs((self.clock)()) {
                self.registry.upsert_provider(input);
            }
        }
        self.adapters_config = adapters_config;
        self
    }

    pub fn adapters_config(&self) -> &LiveObservationAdaptersConfig {
        &self.adapters_config
    }

    pub fn disclosure_consumption_db_path(&self) -> PathBuf {
        self.disclosure_consumption_db_path.clone()
    }

    /// Returns the shared cache [`LiveCacheRevocationBus`] wired into live
    /// observation adapters so binding, principal, and policy revocations
    /// immediately purge and block cached observations (`F-02`).
    pub fn cache_revocation_bus(&self) -> &Arc<LiveCacheRevocationBus> {
        &self.cache_revocation_bus
    }

    /// Propagates a principal revocation into both the runtime revocation bus
    /// and the shared live adapter cache revocation bus (`F-02`).
    pub fn revoke_principal(&self, principal_id: &PrincipalId) {
        let now = (self.clock)();
        let _ = self.revocation_bus.revoke_principal(principal_id, now);
        self.cache_revocation_bus
            .revoke_principal(principal_id, now);
    }

    /// Advances the minimum active `policy_version` for `principal_id` on both
    /// the runtime revocation bus and the shared live adapter cache bus (`F-02`).
    pub fn advance_policy_version(&self, principal_id: &PrincipalId, min_policy_version: u64) {
        let now = (self.clock)();
        let _ = self
            .revocation_bus
            .advance_policy_version(principal_id, min_policy_version, now);
        self.cache_revocation_bus
            .advance_policy_version(principal_id, min_policy_version, now);
    }

    pub fn with_revocation_bus(mut self, bus: Arc<RuntimeRevocationBus>) -> Self {
        self.revocation_bus = bus;
        self
    }

    pub fn with_clock(mut self, clock: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>) -> Self {
        self.clock = clock;
        self
    }

    pub fn revocation_bus(&self) -> &Arc<RuntimeRevocationBus> {
        &self.revocation_bus
    }

    pub const fn mode(&self) -> Mode {
        self.mode
    }

    pub fn live_dependencies(&self) -> &LiveDependencies {
        &self.live_deps
    }

    pub fn registry(&self) -> &LiveProviderRegistry {
        &self.registry
    }

    pub fn live_store_path(&self) -> &Path {
        &self.live_store_path
    }

    pub fn now(&self) -> DateTime<Utc> {
        (self.clock)()
    }

    /// Registers the authoritative owner principal for a live room and grants
    /// them membership without allowing non-owner callers to claim ownership.
    pub fn set_room_owner(&self, room_id: &str, owner_principal_id: &str) {
        if let Ok(mut guard) = self.room_owners.write() {
            guard.insert(room_id.to_owned(), owner_principal_id.to_owned());
        }
        self.authorize_room_member(room_id, owner_principal_id);
    }

    /// Resolves the authoritative owner principal of `room_id` from the room
    /// registry or the isolated live SQLite `rooms` table.
    pub async fn room_owner(&self, room_id: &str) -> Option<String> {
        if let Ok(guard) = self.room_owners.read() {
            if let Some(owner) = guard.get(room_id) {
                return Some(owner.clone());
            }
        }
        if self.mode == Mode::Live && self.live_store_path.is_file() {
            if let Ok(pool) = self.open_live_store_pool_readonly().await {
                let owner: Option<String> =
                    sqlx::query_scalar("SELECT owner_principal_id FROM rooms WHERE id = ?")
                        .bind(room_id)
                        .fetch_optional(&pool)
                        .await
                        .ok()
                        .flatten();
                pool.close().await;
                if owner.is_some() {
                    return owner;
                }
            }
        }
        None
    }

    /// Returns the sorted set of authorized human member principal IDs for `room_id`.
    pub async fn room_human_members(&self, room_id: &str) -> Vec<String> {
        let mut members = BTreeSet::new();
        if let Some(owner) = self.room_owner(room_id).await {
            members.insert(owner);
        }
        if let Ok(guard) = self.authorized_rooms.read() {
            if let Some(set) = guard.get(room_id) {
                for id in set {
                    members.insert(id.clone());
                }
            }
        }
        if self.mode == Mode::Live && self.live_store_path.is_file() {
            if let Ok(pool) = self.open_live_store_pool_readonly().await {
                let rows: Vec<String> = sqlx::query_scalar(
                    "SELECT rm.principal_id
                     FROM room_members rm
                     JOIN principals p ON p.id = rm.principal_id
                     WHERE rm.room_id = ? AND p.kind = 'human'",
                )
                .bind(room_id)
                .fetch_all(&pool)
                .await
                .unwrap_or_default();
                pool.close().await;
                for id in rows {
                    members.insert(id);
                }
            }
        }
        members.into_iter().collect()
    }

    /// Registers an authorized room membership set for live routes and SSE delivery.
    pub fn authorize_room_member(&self, room_id: &str, principal_id: &str) {
        if let Ok(mut guard) = self.authorized_rooms.write() {
            guard
                .entry(room_id.to_owned())
                .or_default()
                .insert(principal_id.to_owned());
        }
    }

    /// Revokes a principal's live room membership and signals SSE authorization reset.
    pub fn revoke_room_member(&self, room_id: &str, principal_id: &str) {
        if let Ok(mut guard) = self.authorized_rooms.write() {
            if let Some(members) = guard.get_mut(room_id) {
                members.remove(principal_id);
            }
        }
        if let Some(log) = self.events.get() {
            log.signal_authorization_changed(room_id, principal_id);
        }
    }

    /// Checks whether `principal_id` is authorized to access `room_id` in live mode.
    /// Returns `Some(true)` for members, `Some(false)` for unauthorized principals,
    /// and `None` when `room_id` does not exist.
    pub async fn is_room_member(&self, room_id: &str, principal_id: &str) -> Option<bool> {
        if room_id == LIVE_PORTFOLIO_ROOM_ID {
            // Live portfolio room is owner-only.
            return Some(self.is_live_portfolio_owner(principal_id).await);
        }
        if let Ok(guard) = self.authorized_rooms.read() {
            if let Some(members) = guard.get(room_id) {
                return Some(members.contains(principal_id));
            }
        }
        // Also check the isolated live SQLite store's room_members / rooms tables if present.
        if self.mode == Mode::Live && self.live_store_path.is_file() {
            if let Ok(pool) = self.open_live_store_pool_readonly().await {
                let row: Option<(String, i64)> = sqlx::query_as(
                    "SELECT r.owner_principal_id,
                            (SELECT COUNT(*) FROM room_members rm
                             WHERE rm.room_id = r.id AND rm.principal_id = ?) AS member_cnt
                     FROM rooms r
                     WHERE r.id = ?",
                )
                .bind(principal_id)
                .bind(room_id)
                .fetch_optional(&pool)
                .await
                .ok()
                .flatten();
                pool.close().await;
                if let Some((owner, member_cnt)) = row {
                    return Some(owner == principal_id || member_cnt > 0);
                }
            }
        }
        None
    }

    async fn is_live_portfolio_owner(&self, principal_id: &str) -> bool {
        if principal_id == crate::auth::LOCAL_OWNER_PRINCIPAL_ID {
            return true;
        }
        if self.mode == Mode::Live {
            return LivePortfolioStore::owner_has_import_readonly(
                &self.live_store_path,
                principal_id,
            )
            .await
            .unwrap_or(false);
        }
        false
    }

    async fn open_live_store_pool_readonly(&self) -> Result<SqlitePool, sqlx::Error> {
        let options = SqliteConnectOptions::new()
            .filename(&self.live_store_path)
            .create_if_missing(false)
            .read_only(true);
        SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
    }

    /// Returns the durable live event log (lazily initialized in live mode only).
    pub async fn event_log(&self) -> Result<LiveEventLog, sqlx::Error> {
        let pool = self.sidecar_pool().await?;
        let clock = Arc::clone(&self.clock);
        let log = self
            .events
            .get_or_try_init(|| async move {
                LiveEventLog::from_pool(pool)
                    .await
                    .map(|l| l.with_clock(clock))
            })
            .await?;
        Ok(log.clone())
    }

    pub(crate) async fn sidecar_pool(&self) -> Result<SqlitePool, sqlx::Error> {
        let path = self.sidecar_db_path.clone();
        let pool = self
            .sidecar_pool
            .get_or_try_init(|| async move {
                let pool = open_private_sidecar_sqlite(&path).await?;
                init_sidecar_tables(&pool).await?;
                Ok::<SqlitePool, sqlx::Error>(pool)
            })
            .await?;
        Ok(pool.clone())
    }

    /// Reads the latest committed `StoredLivePortfolioBundle` for `owner_principal_id`
    /// (with optional `provider_binding_id` filter) authoritatively from the unified
    /// `LivePortfolioStore` in `live/store.sqlite3` (`TQ-105`).
    ///
    /// Returns `Ok(None)` in synthetic mode or when no live book has been imported.
    pub async fn latest_bundle_for_owner(
        &self,
        owner_principal_id: &str,
        provider_binding_id: Option<&str>,
    ) -> Result<Option<StoredLivePortfolioBundle>, sqlx::Error> {
        if self.mode != Mode::Live {
            return Ok(None);
        }
        match LivePortfolioStore::read_latest_for_owner_readonly(
            &self.live_store_path,
            owner_principal_id,
            provider_binding_id,
        )
        .await
        {
            Ok(Some(persisted)) => Ok(Some(persisted_record_to_bundle(persisted))),
            Ok(None) => Ok(None),
            Err(LivePortfolioStoreError::Storage(err)) => Err(err),
            Err(other) => Err(sqlx::Error::Io(std::io::Error::other(other.to_string()))),
        }
    }

    /// Returns whether ANY local portfolio import exists in the unified live store
    /// `live/store.sqlite3` (used for unauthenticated `Health.live_providers`
    /// without exposing holdings).
    pub async fn any_live_portfolio_record(&self) -> Option<PortfolioImportRecord> {
        if self.mode != Mode::Live {
            return None;
        }
        LivePortfolioStore::read_any_latest_readonly(&self.live_store_path)
            .await
            .ok()
            .flatten()
            .map(|persisted| persisted_record_to_bundle(persisted).record)
    }

    /// Evaluates `Health.live_providers` for `/api/v1/health` and `/api/v1/diagnostics`.
    /// Returns `None` in synthetic mode (strictly omitted per OpenAPI) and `Some(providers)` in live mode.
    pub async fn evaluate_health_live_providers(&self) -> Option<Vec<ProviderHealthSummary>> {
        if self.mode != Mode::Live {
            return None;
        }
        let now = (self.clock)();
        let latest = self.any_live_portfolio_record().await;
        let reg = self.registry.snapshot();
        let inputs = build_default_provider_inputs(
            Mode::Live,
            &self.live_deps,
            &self.adapters_config,
            latest.as_ref(),
            &reg,
            now,
        );
        evaluate_live_providers(&inputs, &reg.provider_conflict_counts, now).ok()
    }

    /// Synthesizes `LiveProvidersStatus` for `GET /api/v1/live/providers/status`.
    pub async fn live_providers_status_for_principal(
        &self,
        owner_principal_id: &str,
        provider_kind_filter: Option<LiveProviderKind>,
        status_filter: Option<LiveProviderStatus>,
    ) -> Option<LiveProvidersStatus> {
        let now = (self.clock)();
        let latest = if self.mode == Mode::Live {
            self.latest_bundle_for_owner(owner_principal_id, None)
                .await
                .ok()
                .flatten()
                .map(|b| b.record)
        } else {
            None
        };
        let reg = self.registry.snapshot();
        let inputs = build_default_provider_inputs(
            self.mode,
            &self.live_deps,
            &self.adapters_config,
            latest.as_ref(),
            &reg,
            now,
        );
        let op_mode = match self.mode {
            Mode::Synthetic => LiveOperatingMode::Synthetic,
            Mode::Live => LiveOperatingMode::Live,
        };
        let portfolio_configured = self.mode == Mode::Live && latest.is_some();
        let conflict_count = if self.mode == Mode::Live {
            reg.total_conflict_count
        } else {
            0
        };
        let conflict_map = if self.mode == Mode::Live {
            reg.provider_conflict_counts
        } else {
            BTreeMap::new()
        };
        let mut status = build_live_providers_status(
            op_mode,
            portfolio_configured,
            conflict_count,
            &inputs,
            &conflict_map,
            now,
        )
        .ok()?;

        if let Some(kind) = provider_kind_filter {
            status.providers.retain(|p| p.provider_kind == kind);
        }
        if let Some(st) = status_filter {
            status.providers.retain(|p| p.status == st);
        }
        Some(status)
    }

    /// Revokes an owner-scoped portfolio `ServiceBinding` inside the isolated live store
    /// and immediately purges cached live observations for that binding (`F-02`).
    pub async fn mark_binding_revoked_in_live_store(
        &self,
        owner_principal_id: &str,
        binding_id: &str,
    ) -> Result<(), sqlx::Error> {
        let now = (self.clock)();
        let _ = self.revocation_bus.revoke_service_binding(binding_id, now);
        self.cache_revocation_bus
            .revoke_service_binding(binding_id, now);
        let pool = self.sidecar_pool().await?;
        sqlx::query(
            "INSERT OR REPLACE INTO live_revoked_bindings (binding_id, owner_principal_id, revoked_at)
             VALUES (?, ?, ?)",
        )
        .bind(binding_id)
        .bind(owner_principal_id)
        .bind(now.to_rfc3339_opts(SecondsFormat::Secs, true))
        .execute(&pool)
        .await?;
        Ok(())
    }
}

async fn open_private_sidecar_sqlite(path: &Path) -> Result<SqlitePool, sqlx::Error> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(sqlx::Error::Io)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
    }
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .busy_timeout(Duration::from_secs(5));
    let pool = SqlitePoolOptions::new()
        .max_connections(4)
        .connect_with(options)
        .await?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(pool)
}

async fn init_sidecar_tables(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS live_durable_events (
            room_id TEXT NOT NULL,
            room_seq INTEGER NOT NULL,
            event_id TEXT NOT NULL UNIQUE,
            event_type TEXT NOT NULL,
            entity_id TEXT NOT NULL,
            entity_revision INTEGER NOT NULL,
            cause_kind TEXT NOT NULL,
            actor_principal_id TEXT NOT NULL,
            request_id TEXT NOT NULL,
            occurred_at TEXT NOT NULL,
            payload_json TEXT NOT NULL,
            owner_only_principal_id TEXT,
            PRIMARY KEY (room_id, room_seq)
        )",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS live_revoked_bindings (
            binding_id TEXT NOT NULL PRIMARY KEY,
            owner_principal_id TEXT NOT NULL,
            revoked_at TEXT NOT NULL
        )",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS live_night_wire_rooms (
            room_id TEXT NOT NULL PRIMARY KEY,
            state_json TEXT NOT NULL,
            updated_at TEXT NOT NULL
        )",
    )
    .execute(pool)
    .await?;
    Ok(())
}

// ============================================================================
// Axum Router & HTTP Handlers
// ============================================================================

#[derive(Clone)]
struct LivePortfolioRouteState {
    auth: AuthState,
    service: LivePortfolioService,
}

/// Builds the authenticated live portfolio & provider-status router.
pub fn router(auth: AuthState, service: LivePortfolioService) -> Router {
    Router::new()
        .route(
            PORTFOLIO_IMPORTS_PATH,
            post(create_portfolio_import)
                .layer(DefaultBodyLimit::max(MAX_PORTFOLIO_IMPORT_BODY_BYTES)),
        )
        .route(
            PORTFOLIO_IMPORTS_LATEST_PATH,
            get(get_latest_portfolio_import),
        )
        .route(LIVE_PROVIDERS_STATUS_PATH, get(get_live_providers_status))
        .with_state(LivePortfolioRouteState { auth, service })
}

/// Resolves and authenticates the caller through `PolicyService` while rejecting
/// loopback Host/Origin violations and spoofed identity headers (`403`/`401`).
pub(crate) fn resolve_live_caller(
    auth: &AuthState,
    mode: Mode,
    headers: &HeaderMap,
    method: &Method,
    instance: &str,
) -> Result<(Session, ResolvedCaller), Response> {
    if let Err(code) = validate_request_host_and_origin(headers, method, auth.allowed_origin()) {
        let mut resp = ProblemDetails::forbidden(code, instance).into_response();
        apply_no_store_headers(&mut resp);
        return Err(resp);
    }

    let supplied_principals = extract_client_supplied_principals(headers);
    let session = routes::authenticated_session(auth, headers);
    let caller_identity = session.as_ref().and_then(session_to_caller_identity);
    let policy_mode = match mode {
        Mode::Synthetic => PolicyMode::Synthetic,
        Mode::Live => PolicyMode::Live,
    };
    let policy = PolicyService::new(policy_mode);
    let operation = match *method {
        Method::GET | Method::HEAD => OperationKind::Read,
        Method::DELETE => OperationKind::Delete,
        _ => OperationKind::Write,
    };
    let now_ms = SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0);

    match policy.resolve_caller(CallerResolutionInput {
        authenticated_session: caller_identity,
        client_supplied_principal_ids: &supplied_principals,
        surface: ProtectedSurface::Rest,
        operation,
        policy_revision: Revision::zero(),
        timestamp_epoch_ms: now_ms,
    }) {
        Ok((caller, _audit)) => {
            let Some(session) = session else {
                let mut resp = ProblemDetails::unauthorized(instance).into_response();
                apply_no_store_headers(&mut resp);
                return Err(resp);
            };
            Ok((session, caller))
        }
        Err(denial) => Err(policy_denial_to_response(&denial, instance)),
    }
}

fn session_to_caller_identity(session: &Session) -> Option<CallerIdentity> {
    if session.principal.kind != "human" {
        return None;
    }
    let principal_id = PrincipalId::parse(session.principal.principal_id.as_str()).ok()?;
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

async fn create_portfolio_import(
    State(state): State<LivePortfolioRouteState>,
    uri: Uri,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let (session, caller) = match resolve_live_caller(
        &state.auth,
        state.service.mode(),
        &headers,
        &Method::POST,
        PORTFOLIO_IMPORTS_PATH,
    ) {
        Ok(pair) => pair,
        Err(resp) => return resp,
    };

    if uri.query().is_some() {
        return validation_no_store(
            PORTFOLIO_IMPORTS_PATH,
            "$query",
            "not_allowed",
            "Query parameters are not allowed for this operation.",
        );
    }

    if !routes::is_application_json(&headers) {
        return validation_no_store(
            PORTFOLIO_IMPORTS_PATH,
            "$body",
            "invalid_json",
            "A valid JSON request body is required.",
        );
    }

    let request: PortfolioImportWireRequest = match parse_strict_json_body(
        PORTFOLIO_IMPORTS_PATH,
        body,
        MAX_PORTFOLIO_IMPORT_BODY_BYTES,
    ) {
        Ok(req) => req,
        Err(resp) => return resp,
    };

    // Fail closed with HTTP 409 mode_conflict when invoked in synthetic mode
    // (never opens live store or contacts adapters).
    if state.service.mode() != Mode::Live {
        return portfolio_import_conflict_response(
            PortfolioImportConflictCode::ModeConflict,
            PORTFOLIO_IMPORTS_PATH,
        );
    }

    // Validate wire fields and build authoritative terminalq-live + terminalq-finance book
    // (with deterministic FX normalization for mixed ISO 4217 currencies per PRD-09 D004).
    let now = state.service.now();
    let prepared = match validate_and_prepare_import(&state.service, &request, now).await {
        Ok(prepared) => prepared,
        Err(PrepareImportError::Validation(errors)) => {
            let mut resp =
                ProblemDetails::validation(PORTFOLIO_IMPORTS_PATH, errors).into_response();
            apply_no_store_headers(&mut resp);
            return resp;
        }
        Err(PrepareImportError::FxUnavailable) => {
            let mut resp = ProblemDetails::unavailable(PORTFOLIO_IMPORTS_PATH).into_response();
            apply_no_store_headers(&mut resp);
            return resp;
        }
    };

    // If caller targeted an explicit room_id for portfolio.imported SSE, verify authorization.
    let target_room_id = match request.room_id.as_deref() {
        Some(room_id) => match state
            .service
            .is_room_member(room_id, session.principal.principal_id.as_str())
            .await
        {
            Some(true) => room_id.to_owned(),
            Some(false) => {
                let mut resp =
                    ProblemDetails::forbidden(ForbiddenCode::Forbidden, PORTFOLIO_IMPORTS_PATH)
                        .into_response();
                apply_no_store_headers(&mut resp);
                return resp;
            }
            None => {
                return validation_no_store(
                    PORTFOLIO_IMPORTS_PATH,
                    "room_id",
                    "unknown_room",
                    "Target room identifier is not available for this principal.",
                );
            }
        },
        None => LIVE_PORTFOLIO_ROOM_ID.to_owned(),
    };

    let owner_principal_id = match PrincipalId::parse(session.principal.principal_id.as_str()) {
        Ok(id) => id,
        Err(_) => {
            let mut resp = routes::internal_problem(PORTFOLIO_IMPORTS_PATH);
            apply_no_store_headers(&mut resp);
            return resp;
        }
    };

    // Serialize imports to enforce atomic revision + idempotency checks.
    let _guard = state.service.import_lock.lock().await;

    let sidecar_pool = match state.service.sidecar_pool().await {
        Ok(pool) => pool,
        Err(_) => {
            let mut resp = ProblemDetails::unavailable(PORTFOLIO_IMPORTS_PATH).into_response();
            apply_no_store_headers(&mut resp);
            return resp;
        }
    };

    // Open the single authoritative live SQLite store (`live/store.sqlite3`)
    // scoped to this human owner (refuses synthetic stores fail-closed, TQ-105).
    let live_store = match LivePortfolioStore::open_owner_scoped(
        state.service.live_store_path(),
        owner_principal_id.clone(),
        session.principal.display_name.as_str(),
    )
    .await
    {
        Ok(store) => store,
        Err(LivePortfolioStoreError::SyntheticStoreForbidden) => {
            return portfolio_import_conflict_response(
                PortfolioImportConflictCode::ModeConflict,
                PORTFOLIO_IMPORTS_PATH,
            );
        }
        Err(_) => {
            let mut resp = ProblemDetails::unavailable(PORTFOLIO_IMPORTS_PATH).into_response();
            apply_no_store_headers(&mut resp);
            return resp;
        }
    };

    let response = commit_unified_portfolio_import(
        &state.service,
        &sidecar_pool,
        &live_store,
        &owner_principal_id,
        &session,
        &caller,
        &request,
        prepared,
        &target_room_id,
        now,
    )
    .await;
    live_store.close().await;
    response
}

#[allow(clippy::too_many_arguments)]
async fn commit_unified_portfolio_import(
    service: &LivePortfolioService,
    sidecar_pool: &SqlitePool,
    live_store: &LivePortfolioStore,
    owner_principal_id: &PrincipalId,
    session: &Session,
    caller: &ResolvedCaller,
    request: &PortfolioImportWireRequest,
    prepared: PreparedPortfolioImport,
    target_room_id: &str,
    now: DateTime<Utc>,
) -> Response {
    let owner_id = session.principal.principal_id.as_str();
    let now_rfc3339 = now.to_rfc3339_opts(SecondsFormat::Secs, true);
    let now_ms = u64::try_from(now.timestamp_millis().max(0)).unwrap_or(0);
    let live_pool = live_store.pool();

    // Ensure principal exists in live_pool so ServiceBindingStore FK constraints succeed.
    if sqlx::query(
        "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at)
         VALUES (?, 'human', ?, ?)",
    )
    .bind(owner_id)
    .bind(session.principal.display_name.as_str())
    .bind(&now_rfc3339)
    .execute(live_pool)
    .await
    .is_err()
    {
        let mut resp = ProblemDetails::unavailable(PORTFOLIO_IMPORTS_PATH).into_response();
        apply_no_store_headers(&mut resp);
        return resp;
    }

    let binding_store = ServiceBindingStore::new(live_pool.clone(), PolicyMode::Live);

    // Check explicit provider_binding_id if supplied (enforcing ownership & revocation).
    let resolved_binding: Option<(String, String)> = match request.provider_binding_id.as_deref() {
        Some(binding_id) => {
            let sidecar_revoked: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM live_revoked_bindings WHERE binding_id = ?",
            )
            .bind(binding_id)
            .fetch_one(sidecar_pool)
            .await
            .unwrap_or(0);
            if sidecar_revoked > 0 {
                return portfolio_import_conflict_response(
                    PortfolioImportConflictCode::BindingRevoked,
                    PORTFOLIO_IMPORTS_PATH,
                );
            }

            match binding_store
                .get(caller, binding_id, &now_rfc3339, now_ms)
                .await
            {
                Ok(binding) => {
                    if binding.provider != ServiceProviderKind::Portfolio {
                        return validation_no_store(
                            PORTFOLIO_IMPORTS_PATH,
                            "provider_binding_id",
                            "invalid_provider",
                            "Provider binding must be a read-only portfolio binding.",
                        );
                    }
                    if binding.status != ServiceConnectionStatus::Connected {
                        return portfolio_import_conflict_response(
                            PortfolioImportConflictCode::BindingRevoked,
                            PORTFOLIO_IMPORTS_PATH,
                        );
                    }
                    Some((binding.binding_id, binding.vault_ref.as_str().to_owned()))
                }
                Err(ServiceBindingError::Unauthorized(_)) => {
                    let mut resp =
                        ProblemDetails::forbidden(ForbiddenCode::Forbidden, PORTFOLIO_IMPORTS_PATH)
                            .into_response();
                    apply_no_store_headers(&mut resp);
                    return resp;
                }
                Err(ServiceBindingError::NotFound) => {
                    return validation_no_store(
                        PORTFOLIO_IMPORTS_PATH,
                        "provider_binding_id",
                        "unknown_binding",
                        "Provider binding identifier was not found for this owner.",
                    );
                }
                Err(_) => {
                    let mut resp =
                        ProblemDetails::unavailable(PORTFOLIO_IMPORTS_PATH).into_response();
                    apply_no_store_headers(&mut resp);
                    return resp;
                }
            }
        }
        None => None,
    };

    // Compute canonical JSON request fingerprint including expected_revision (F-07).
    let request_fingerprint_hex = compute_import_fingerprint(
        owner_id,
        request,
        &prepared.book.content_sha256,
        target_room_id,
    );
    let store_fingerprint = RequestFingerprint::from_bytes(request_fingerprint_hex.as_bytes());

    // Check principal-scoped idempotency_key against `live/store.sqlite3` BEFORE
    // creating any new ServiceBinding or emitting SSE events.
    if let Some(idem_key_raw) = request.idempotency_key.as_deref() {
        let Ok(parsed_idem) = IdempotencyKey::parse(idem_key_raw) else {
            let mut resp = routes::internal_problem(PORTFOLIO_IMPORTS_PATH);
            apply_no_store_headers(&mut resp);
            return resp;
        };
        match live_store
            .lookup_idempotency(owner_principal_id, &parsed_idem, &store_fingerprint)
            .await
        {
            Ok(Some(existing)) => {
                let mut record = persisted_record_to_bundle(existing).record;
                record.idempotency_replayed = Some(true);
                let event_log = match service.event_log().await {
                    Ok(log) => log,
                    Err(_) => {
                        let mut resp =
                            ProblemDetails::unavailable(PORTFOLIO_IMPORTS_PATH).into_response();
                        apply_no_store_headers(&mut resp);
                        return resp;
                    }
                };
                if finalize_portfolio_import_side_effects(
                    service,
                    &event_log,
                    owner_principal_id,
                    target_room_id,
                    &record,
                )
                .await
                .is_err()
                {
                    let mut resp =
                        ProblemDetails::unavailable(PORTFOLIO_IMPORTS_PATH).into_response();
                    apply_no_store_headers(&mut resp);
                    return resp;
                }
                return json_no_store(StatusCode::CREATED, record);
            }
            Ok(None) => {}
            Err(LivePortfolioStoreError::ImportConflict { .. }) => {
                return portfolio_import_conflict_response(
                    PortfolioImportConflictCode::ConflictingIdempotencyKey,
                    PORTFOLIO_IMPORTS_PATH,
                );
            }
            Err(_) => {
                let mut resp = ProblemDetails::unavailable(PORTFOLIO_IMPORTS_PATH).into_response();
                apply_no_store_headers(&mut resp);
                return resp;
            }
        }
    }

    // Check optimistic concurrency BEFORE creating any new ServiceBinding.
    let current_revision = match live_store.current_room_revision().await {
        Ok(rev) => rev,
        Err(_) => {
            let mut resp = ProblemDetails::unavailable(PORTFOLIO_IMPORTS_PATH).into_response();
            apply_no_store_headers(&mut resp);
            return resp;
        }
    };
    if let Some(expected) = request.expected_revision {
        if expected.unmatchable_guard() != current_revision {
            return portfolio_import_conflict_response(
                PortfolioImportConflictCode::StaleRevision,
                PORTFOLIO_IMPORTS_PATH,
            );
        }
    }

    let next_revision = current_revision.saturating_add(1);
    let effective_idem_key = request
        .idempotency_key
        .clone()
        .unwrap_or_else(|| format!("pimp_{}_{}", next_revision, &request_fingerprint_hex[..16]));
    let Ok(store_idem_key) = IdempotencyKey::parse(effective_idem_key.clone()) else {
        let mut resp = routes::internal_problem(PORTFOLIO_IMPORTS_PATH);
        apply_no_store_headers(&mut resp);
        return resp;
    };

    // Derive deterministic contract-valid identifiers.
    let short_hex = derive_short_hex(owner_id, &effective_idem_key, &prepared.book.content_sha256);
    let import_id = format!("pimp_live_{short_hex}");

    // Reuse or create owner-scoped read-only ServiceBinding with zero automatic bot grants.
    // Fails closed if ServiceBinding persistence fails (never returns a phantom binding_id, F-12).
    let (provider_binding_id, vault_ref) = match resolved_binding {
        Some(pair) => pair,
        None => {
            let candidate_binding_id = format!("bnd_portfolio_{short_hex}");
            let candidate_vault_ref = format!("vlt_live_portfolio_{short_hex}");
            let account_ref = format!("local_book_{short_hex}");
            match binding_store
                .connect(
                    caller,
                    ConnectServiceBindingRequest {
                        binding_id: candidate_binding_id.clone(),
                        provider: ServiceProviderKind::Portfolio,
                        account_ref,
                        account_label: prepared.account_label.clone(),
                        granted_scopes: vec![
                            "portfolio:read".to_owned(),
                            "portfolio:positions:read".to_owned(),
                            "portfolio:balances:read".to_owned(),
                        ],
                        vault_ref: candidate_vault_ref.clone(),
                        vault_status: VaultStatus::Available,
                        processing_policy: None,
                        expires_at: None,
                        now: now_rfc3339.clone(),
                        timestamp_epoch_ms: now_ms,
                    },
                )
                .await
            {
                Ok(binding) => (binding.binding_id, binding.vault_ref.as_str().to_owned()),
                Err(ServiceBindingError::Unauthorized(_)) => {
                    let mut resp =
                        ProblemDetails::forbidden(ForbiddenCode::Forbidden, PORTFOLIO_IMPORTS_PATH)
                            .into_response();
                    apply_no_store_headers(&mut resp);
                    return resp;
                }
                Err(ServiceBindingError::Conflict { .. }) => {
                    match binding_store
                        .get(caller, &candidate_binding_id, &now_rfc3339, now_ms)
                        .await
                    {
                        Ok(existing)
                            if existing.provider == ServiceProviderKind::Portfolio
                                && existing.status == ServiceConnectionStatus::Connected =>
                        {
                            (existing.binding_id, existing.vault_ref.as_str().to_owned())
                        }
                        Ok(_) => {
                            return portfolio_import_conflict_response(
                                PortfolioImportConflictCode::BindingRevoked,
                                PORTFOLIO_IMPORTS_PATH,
                            );
                        }
                        Err(_) => {
                            let mut resp =
                                ProblemDetails::unavailable(PORTFOLIO_IMPORTS_PATH).into_response();
                            apply_no_store_headers(&mut resp);
                            return resp;
                        }
                    }
                }
                Err(_) => {
                    let mut resp =
                        ProblemDetails::unavailable(PORTFOLIO_IMPORTS_PATH).into_response();
                    apply_no_store_headers(&mut resp);
                    return resp;
                }
            }
        }
    };

    // Prepare durable event log BEFORE committing so SSE failure fails closed (F-04).
    let event_log = match service.event_log().await {
        Ok(log) => log,
        Err(_) => {
            let mut resp = ProblemDetails::unavailable(PORTFOLIO_IMPORTS_PATH).into_response();
            apply_no_store_headers(&mut resp);
            return resp;
        }
    };

    let (expected_room_revision, unmatchable_expected_room_revision) =
        match request.expected_revision {
            None => (None, None),
            Some(ExpectedRevision::FitsU64(v)) => match Revision::new(v) {
                Ok(rev) => (Some(rev), None),
                Err(_) => (None, Some(v)),
            },
            Some(ExpectedRevision::AboveU64) => (None, Some(u64::MAX)),
        };

    let store_req = ImportPortfolioRequest {
        owner_principal_id: owner_principal_id.clone(),
        idempotency_key: store_idem_key,
        source_format: request.source_format,
        book: prepared.book,
        imported_at: now,
        vault_ref: Some(vault_ref),
    };
    let store_opts = PortfolioImportOptions {
        account_label: Some(prepared.account_label),
        provider_binding_id: Some(provider_binding_id.clone()),
        single_name_cap_pct: prepared.single_name_cap_pct,
        warnings: prepared.warnings,
        holding_asset_class_overrides: prepared.holding_asset_class_overrides,
        expected_room_revision,
        unmatchable_expected_room_revision,
        request_fingerprint_override: Some(store_fingerprint),
        import_id_override: Some(import_id),
        event_id_override: Some(format!("evt_live_pimp_{short_hex}")),
    };

    // Single authoritative atomic commit into `live/store.sqlite3` (TQ-105).
    let receipt = match live_store
        .import_book_with_options(store_req, store_opts)
        .await
    {
        Ok(receipt) => receipt,
        Err(LivePortfolioStoreError::ImportConflict { .. }) => {
            return portfolio_import_conflict_response(
                PortfolioImportConflictCode::ConflictingIdempotencyKey,
                PORTFOLIO_IMPORTS_PATH,
            );
        }
        Err(LivePortfolioStoreError::StaleRevision { .. }) => {
            return portfolio_import_conflict_response(
                PortfolioImportConflictCode::StaleRevision,
                PORTFOLIO_IMPORTS_PATH,
            );
        }
        Err(LivePortfolioStoreError::SyntheticStoreForbidden) => {
            return portfolio_import_conflict_response(
                PortfolioImportConflictCode::ModeConflict,
                PORTFOLIO_IMPORTS_PATH,
            );
        }
        Err(_) => {
            let mut resp = ProblemDetails::unavailable(PORTFOLIO_IMPORTS_PATH).into_response();
            apply_no_store_headers(&mut resp);
            return resp;
        }
    };

    let mut record = persisted_record_to_bundle(receipt.record).record;
    record.idempotency_replayed = Some(receipt.replayed);

    if finalize_portfolio_import_side_effects(
        service,
        &event_log,
        owner_principal_id,
        target_room_id,
        &record,
    )
    .await
    .is_err()
    {
        let mut resp = ProblemDetails::unavailable(PORTFOLIO_IMPORTS_PATH).into_response();
        apply_no_store_headers(&mut resp);
        return resp;
    }

    json_no_store(StatusCode::CREATED, record)
}

/// Idempotently emits the durable `portfolio.imported` SSE frame (inserting and
/// broadcasting strictly once per `import_id`) and ensures the active read-only
/// `ServiceBinding` is registered on `RevocationBus`, allowing clean recovery on
/// idempotent retry after any transient sidecar failure (`F-03`).
async fn finalize_portfolio_import_side_effects(
    service: &LivePortfolioService,
    event_log: &LiveEventLog,
    owner_principal_id: &PrincipalId,
    target_room_id: &str,
    record: &PortfolioImportRecord,
) -> Result<(), sqlx::Error> {
    let owner_id = owner_principal_id.as_str();
    let suffix = record
        .import_id
        .strip_prefix("pimp_live_")
        .or_else(|| record.import_id.strip_prefix("book_live_"))
        .unwrap_or(&record.import_id);
    let event_id = format!("evt_pimp_{suffix}");
    let request_id = format!("req_pimp_{suffix}");
    let event_payload = serde_json::json!({
        "import_id": record.import_id,
        "owner_principal_id": record.owner_principal_id,
        "provider_binding_id": record.provider_binding_id,
        "source_format": record.source_format,
        "as_of": record.as_of,
        "currency": record.currency,
        "holding_count": record.holding_count,
        "cap_eligible_count": record.cap_eligible_count,
        "watchlist_count": record.watchlist_count,
        "content_sha256": record.content_sha256,
        "revision": record.revision,
        "read_only": true,
        "auto_granted_bot_count": 0,
        "imported_at": record.imported_at,
    });
    let owner_only = if target_room_id == LIVE_PORTFOLIO_ROOM_ID {
        Some(owner_id)
    } else {
        None
    };

    let _ = event_log
        .append_and_publish_idempotent(
            target_room_id,
            &event_id,
            "portfolio.imported",
            &record.import_id,
            record.revision,
            "mutation",
            owner_id,
            &request_id,
            &record.imported_at,
            &event_payload,
            owner_only,
        )
        .await?;

    if let Ok(acct_ref) = AccountRef::parse(format!("acct_local_{suffix}")) {
        let _ = service
            .revocation_bus()
            .register_service_binding(ServiceBindingRegistration {
                binding_id: record.provider_binding_id.clone(),
                owner_principal_id: owner_principal_id.clone(),
                account_ref: acct_ref,
                policy_version: 1,
            });
    }

    Ok(())
}

async fn get_latest_portfolio_import(
    State(state): State<LivePortfolioRouteState>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let (session, _caller) = match resolve_live_caller(
        &state.auth,
        state.service.mode(),
        &headers,
        &Method::GET,
        PORTFOLIO_IMPORTS_LATEST_PATH,
    ) {
        Ok(pair) => pair,
        Err(resp) => return resp,
    };

    let binding_filter = match parse_latest_import_query(uri.query()) {
        Ok(filter) => filter,
        Err(errors) => {
            let mut resp =
                ProblemDetails::validation(PORTFOLIO_IMPORTS_LATEST_PATH, errors).into_response();
            apply_no_store_headers(&mut resp);
            return resp;
        }
    };

    if state.service.mode() != Mode::Live {
        let mut resp =
            ProblemDetails::not_found(NotFoundCode::NotFound, PORTFOLIO_IMPORTS_LATEST_PATH)
                .into_response();
        apply_no_store_headers(&mut resp);
        return resp;
    }

    match state
        .service
        .latest_bundle_for_owner(
            session.principal.principal_id.as_str(),
            binding_filter.as_deref(),
        )
        .await
    {
        Ok(Some(bundle)) => json_no_store(StatusCode::OK, bundle.record),
        Ok(None) => {
            let mut resp =
                ProblemDetails::not_found(NotFoundCode::NotFound, PORTFOLIO_IMPORTS_LATEST_PATH)
                    .into_response();
            apply_no_store_headers(&mut resp);
            resp
        }
        Err(_) => {
            let mut resp =
                ProblemDetails::unavailable(PORTFOLIO_IMPORTS_LATEST_PATH).into_response();
            apply_no_store_headers(&mut resp);
            resp
        }
    }
}

async fn get_live_providers_status(
    State(state): State<LivePortfolioRouteState>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let (session, _caller) = match resolve_live_caller(
        &state.auth,
        state.service.mode(),
        &headers,
        &Method::GET,
        LIVE_PROVIDERS_STATUS_PATH,
    ) {
        Ok(pair) => pair,
        Err(resp) => return resp,
    };

    let (provider_kind, status_filter) = match parse_provider_status_query(uri.query()) {
        Ok(filters) => filters,
        Err(errors) => {
            let mut resp =
                ProblemDetails::validation(LIVE_PROVIDERS_STATUS_PATH, errors).into_response();
            apply_no_store_headers(&mut resp);
            return resp;
        }
    };

    match state
        .service
        .live_providers_status_for_principal(
            session.principal.principal_id.as_str(),
            provider_kind,
            status_filter,
        )
        .await
    {
        Some(status) => json_no_store(StatusCode::OK, status),
        None => {
            let mut resp = ProblemDetails::unavailable(LIVE_PROVIDERS_STATUS_PATH).into_response();
            apply_no_store_headers(&mut resp);
            resp
        }
    }
}

// ============================================================================
// Unified Store-to-Wire Projection (TQ-105 / TQ-132)
// ============================================================================

const DEFAULT_CLI_ACCOUNT_LABEL: &str = "Local Portfolio Book (Read-Only)";

/// Projects an authoritative [`PersistedPortfolioImportRecord`] stored in
/// `live/store.sqlite3` into the OpenAPI-aligned [`StoredLivePortfolioBundle`],
/// preserving exact fractional shares, currency-aware display strings, and
/// optional mixed-currency FX provenance identically for CLI and API imports.
pub fn persisted_record_to_bundle(
    persisted: PersistedPortfolioImportRecord,
) -> StoredLivePortfolioBundle {
    let PersistedPortfolioImportRecord {
        import,
        account_label,
        single_name_cap_pct,
        warnings,
        holding_asset_class_overrides,
    } = persisted;

    let effective_risk_band = import.book.cap_evaluation.risk_band;
    let custom_cap_pct =
        single_name_cap_pct.unwrap_or_else(|| f64::from(effective_risk_band.cap_pct()));

    let mut holdings = Vec::with_capacity(import.book.valued_portfolio.holdings.len());
    let mut cap_eligible_count = 0_usize;
    for vh in &import.book.valued_portfolio.holdings {
        if vh.cap_eligible {
            cap_eligible_count += 1;
        }
        let mut flags = Vec::new();
        if vh.cap_eligible && vh.weight_pct > custom_cap_pct + 0.05 {
            flags.push("cap".to_owned());
        }
        let asset_class = holding_asset_class_overrides
            .get(&vh.symbol)
            .map(String::as_str)
            .filter(|raw| {
                matches!(
                    *raw,
                    "single_name_equity" | "equity_etf" | "fixed_income_etf" | "bond" | "cash"
                )
            })
            .unwrap_or_else(|| asset_class_wire_str(vh.asset_class))
            .to_owned();

        holdings.push(PortfolioImportedHolding {
            symbol: vh.symbol.clone(),
            name: vh.name.clone(),
            asset_class,
            cap_eligible: vh.cap_eligible,
            quantity: vh.shares.unwrap_or(0.0),
            market_value: vh.market_value,
            market_value_display: vh.market_value_display.clone(),
            weight_pct: vh.weight_pct,
            weight_display: vh.weight_display.clone(),
            currency: import.book.currency.clone(),
            cost_basis: vh.cost_basis,
            sector: vh.sector.clone(),
            flags,
            source_currency: vh.source_currency.clone(),
            source_market_value: vh.source_market_value,
            fx_rate_applied: vh.fx_rate_applied,
            fx_as_of: vh.fx_as_of.clone(),
        });
    }

    let watchlist_symbols: Vec<String> = import
        .book
        .watchlist
        .as_ref()
        .map(|wl| wl.entries.iter().map(|e| e.symbol.clone()).collect())
        .unwrap_or_default();

    let cap_status = compute_wire_cap_status(&import.book, single_name_cap_pct);
    let target_mix = import.book.target_mix.map(|tm| {
        let display = format!(
            "Target {}% eq \u{00B7} {}% FI \u{00B7} {}% cash",
            format_compact_pct(tm.equity_pct()),
            format_compact_pct(tm.fixed_income_pct()),
            format_compact_pct(tm.cash_pct()),
        );
        PortfolioTargetMixSummary {
            equity_pct: tm.equity_pct(),
            fixed_income_pct: tm.fixed_income_pct(),
            cash_pct: tm.cash_pct(),
            total_pct: tm.sum_pct(),
            single_name_cap_pct,
            display,
        }
    });

    let vault_ref = import.service_binding.vault_ref.unwrap_or_else(|| {
        let short: String = import.book.content_sha256.chars().take(16).collect();
        format!("vlt_live_portfolio_{short}")
    });

    let record = PortfolioImportRecord {
        import_id: import.import_id,
        owner_principal_id: import.owner_principal_id,
        provider_binding_id: import.service_binding.binding_id,
        vault_ref,
        mode: "live".to_owned(),
        source_format: import.source_format,
        account_label: account_label.unwrap_or_else(|| DEFAULT_CLI_ACCOUNT_LABEL.to_owned()),
        as_of: import.book.as_of.clone(),
        currency: import.book.currency.clone(),
        revision: import.room_revision,
        content_sha256: import.book.content_sha256.clone(),
        holding_count: holdings.len(),
        cap_eligible_count,
        watchlist_count: watchlist_symbols.len(),
        total_market_value: import.book.valued_portfolio.total_value,
        total_market_value_display: import.book.valued_portfolio.total_value_display.clone(),
        read_only: true,
        auto_granted_bot_count: 0,
        target_mix,
        cap_status,
        holdings,
        watchlist_symbols,
        warnings,
        imported_at: import.imported_at,
        idempotency_replayed: None,
    };

    StoredLivePortfolioBundle {
        record,
        book: import.book,
    }
}

// ============================================================================
// Validation, Normalization & Finance Mapping
// ============================================================================

enum PrepareImportError {
    Validation(Vec<ProblemFieldError>),
    FxUnavailable,
}

struct PreparedPortfolioImport {
    account_label: String,
    book: ValidatedPortfolioBook,
    single_name_cap_pct: Option<f64>,
    holding_asset_class_overrides: BTreeMap<String, String>,
    warnings: Vec<String>,
}

struct NormalizedHoldingMeta {
    symbol: String,
    name: String,
    asset_class: String,
    quantity: f64,
    market_value: f64,
    currency: String,
    cost_basis: Option<f64>,
    sector: Option<String>,
}

async fn validate_and_prepare_import(
    service: &LivePortfolioService,
    request: &PortfolioImportWireRequest,
    now: DateTime<Utc>,
) -> Result<PreparedPortfolioImport, PrepareImportError> {
    let mut errors = Vec::new();

    let account_label = request.account_label.trim();
    if account_label.is_empty() || account_label.chars().count() > 120 {
        errors.push(ProblemFieldError::sanitized(
            "account_label",
            "invalid_length",
            "Account label must contain 1 to 120 non-blank characters.",
        ));
    }

    if let Some(ref room_id) = request.room_id {
        if !is_contract_identifier(room_id) {
            errors.push(ProblemFieldError::sanitized(
                "room_id",
                "invalid_identifier",
                "Room identifier must match the contract identifier pattern.",
            ));
        }
    }

    if let Some(ref binding_id) = request.provider_binding_id {
        if !is_contract_identifier(binding_id) {
            errors.push(ProblemFieldError::sanitized(
                "provider_binding_id",
                "invalid_identifier",
                "Provider binding identifier must match the contract identifier pattern.",
            ));
        }
    }

    if let Some(ref idem_key) = request.idempotency_key {
        if !valid_idempotency_key(idem_key) {
            errors.push(ProblemFieldError::sanitized(
                "idempotency_key",
                "invalid_format",
                "Idempotency key must contain 8 to 128 contract-safe characters.",
            ));
        }
    }

    // Enforce OpenAPI allOf exclusivity between holdings (json) and holdings_csv (csv).
    match request.source_format {
        PortfolioIngestFormat::Json => {
            if request.holdings.is_none() {
                errors.push(ProblemFieldError::sanitized(
                    "holdings",
                    "required",
                    "Holdings array is required when source_format is json.",
                ));
            }
            if request.holdings_csv.is_some() {
                errors.push(ProblemFieldError::sanitized(
                    "holdings_csv",
                    "not_allowed",
                    "holdings_csv must not be provided when source_format is json.",
                ));
            }
        }
        PortfolioIngestFormat::Csv => {
            if request.holdings_csv.is_none() {
                errors.push(ProblemFieldError::sanitized(
                    "holdings_csv",
                    "required",
                    "holdings_csv is required when source_format is csv.",
                ));
            }
            if request.holdings.is_some() {
                errors.push(ProblemFieldError::sanitized(
                    "holdings",
                    "not_allowed",
                    "holdings must not be provided when source_format is csv.",
                ));
            }
        }
    }

    if !errors.is_empty() {
        return Err(PrepareImportError::Validation(errors));
    }

    // Parse & normalize holdings metadata from either JSON or pure-Rust RFC 4180 CSV.
    let holding_metas: Vec<NormalizedHoldingMeta> = match request.source_format {
        PortfolioIngestFormat::Json => {
            let raw_holdings = request.holdings.as_ref().expect("checked above");
            if raw_holdings.is_empty() || raw_holdings.len() > MAX_HOLDINGS_COUNT {
                return Err(PrepareImportError::Validation(vec![
                    ProblemFieldError::sanitized(
                        "holdings",
                        "invalid_length",
                        "Holdings must contain between 1 and 500 entries.",
                    ),
                ]));
            }
            let mut metas = Vec::with_capacity(raw_holdings.len());
            for (idx, h) in raw_holdings.iter().enumerate() {
                if h.name.trim().is_empty() || h.name.chars().count() > 160 {
                    errors.push(ProblemFieldError::sanitized(
                        &format!("holdings[{idx}].name"),
                        "invalid_length",
                        "Holding name must contain 1 to 160 characters.",
                    ));
                }
                if !h.quantity.is_finite() || h.quantity < 0.0 {
                    errors.push(ProblemFieldError::sanitized(
                        &format!("holdings[{idx}].quantity"),
                        "out_of_range",
                        "Holding quantity must be a finite non-negative number.",
                    ));
                }
                if !h.market_value.is_finite() || h.market_value < 0.0 {
                    errors.push(ProblemFieldError::sanitized(
                        &format!("holdings[{idx}].market_value"),
                        "out_of_range",
                        "Holding market_value must be a finite non-negative number.",
                    ));
                }
                if let Some(cb) = h.cost_basis {
                    if !cb.is_finite() || cb < 0.0 {
                        errors.push(ProblemFieldError::sanitized(
                            &format!("holdings[{idx}].cost_basis"),
                            "out_of_range",
                            "Holding cost_basis must be a finite non-negative number.",
                        ));
                    }
                }
                if let Some(ref sec) = h.sector {
                    if sec.trim().is_empty() || sec.chars().count() > 80 {
                        errors.push(ProblemFieldError::sanitized(
                            &format!("holdings[{idx}].sector"),
                            "invalid_length",
                            "Holding sector must contain 1 to 80 characters when present.",
                        ));
                    }
                }
                metas.push(NormalizedHoldingMeta {
                    symbol: h.symbol.trim().to_owned(),
                    name: h.name.trim().to_owned(),
                    asset_class: h.asset_class.trim().to_owned(),
                    quantity: h.quantity,
                    market_value: h.market_value,
                    currency: h.currency.trim().to_owned(),
                    cost_basis: h.cost_basis,
                    sector: h.sector.as_deref().map(|s| s.trim().to_owned()),
                });
            }
            if !errors.is_empty() {
                return Err(PrepareImportError::Validation(errors));
            }
            metas
        }
        PortfolioIngestFormat::Csv => {
            let csv_text = request.holdings_csv.as_deref().expect("checked above");
            if csv_text.trim().is_empty() {
                return Err(PrepareImportError::Validation(vec![
                    ProblemFieldError::sanitized(
                        "holdings_csv",
                        "empty_csv",
                        "CSV holdings payload must not be empty.",
                    ),
                ]));
            }
            if csv_text.len() > MAX_HOLDINGS_CSV_BYTES {
                return Err(PrepareImportError::Validation(vec![
                    ProblemFieldError::sanitized(
                        "holdings_csv",
                        "payload_too_large",
                        "CSV holdings payload exceeds the 256 KiB UTF-8 byte limit.",
                    ),
                ]));
            }
            parse_csv_holdings_for_api(csv_text, &request.currency, &request.as_of)
                .map_err(PrepareImportError::Validation)?
        }
    };

    if holding_metas.is_empty() || holding_metas.len() > MAX_HOLDINGS_COUNT {
        return Err(PrepareImportError::Validation(vec![
            ProblemFieldError::sanitized(
                "holdings",
                "invalid_length",
                "Portfolio must contain between 1 and 500 holdings.",
            ),
        ]));
    }

    // Validate optional target_mix (100.0 +/- 0.1 and single_name_cap_pct 1..=100).
    let (validated_target, single_name_cap_pct) = match &request.target_mix {
        Some(tm) => {
            let validated =
                ValidatedTargetMix::new(tm.equity_pct, tm.fixed_income_pct, tm.cash_pct).map_err(
                    |err| PrepareImportError::Validation(ingest_error_to_problem_fields(err)),
                )?;
            if let Some(cap) = tm.single_name_cap_pct {
                if !cap.is_finite() || !(1.0..=100.0).contains(&cap) {
                    return Err(PrepareImportError::Validation(vec![
                        ProblemFieldError::sanitized(
                            "target_mix.single_name_cap_pct",
                            "out_of_range",
                            "single_name_cap_pct must be between 1 and 100 when present.",
                        ),
                    ]));
                }
            }
            (Some(validated), tm.single_name_cap_pct)
        }
        None => (None, None),
    };

    // Validate optional watchlist items (unique uppercase symbols, max 200).
    let validated_watchlist = match &request.watchlist {
        Some(items) => {
            if items.len() > MAX_WATCHLIST_COUNT {
                return Err(PrepareImportError::Validation(vec![
                    ProblemFieldError::sanitized(
                        "watchlist",
                        "invalid_length",
                        "Watchlist may contain at most 200 symbols.",
                    ),
                ]));
            }
            let mut seen = HashSet::with_capacity(items.len());
            let mut entries = Vec::with_capacity(items.len());
            for (idx, item) in items.iter().enumerate() {
                let sym = item.symbol.trim();
                if !is_valid_portfolio_symbol(sym) {
                    errors.push(ProblemFieldError::sanitized(
                        &format!("watchlist[{idx}].symbol"),
                        "invalid_symbol",
                        "Watchlist symbol must match uppercase ticker format.",
                    ));
                    continue;
                }
                if !seen.insert(sym.to_owned()) {
                    errors.push(ProblemFieldError::sanitized(
                        &format!("watchlist[{idx}].symbol"),
                        "duplicate_symbol",
                        "Watchlist symbols must be unique.",
                    ));
                    continue;
                }
                if item.label.trim().is_empty() || item.label.chars().count() > 120 {
                    errors.push(ProblemFieldError::sanitized(
                        &format!("watchlist[{idx}].label"),
                        "invalid_length",
                        "Watchlist label must contain 1 to 120 characters.",
                    ));
                }
                if let Some(ref note) = item.note {
                    if note.chars().count() > 240 {
                        errors.push(ProblemFieldError::sanitized(
                            &format!("watchlist[{idx}].note"),
                            "invalid_length",
                            "Watchlist note must be at most 240 characters.",
                        ));
                    }
                }
                entries.push(WatchlistEntry {
                    symbol: sym.to_owned(),
                    name: Some(item.label.trim().to_owned()),
                    sector: None,
                    priority: None,
                    notes: item.note.as_deref().map(|s| s.trim().to_owned()),
                });
            }
            if !errors.is_empty() {
                return Err(PrepareImportError::Validation(errors));
            }
            if entries.is_empty() {
                None
            } else {
                let mut wl = ValidatedWatchlist {
                    entries,
                    content_sha256: String::new(),
                };
                wl.content_sha256 = wl.recompute_content_sha256();
                Some(wl)
            }
        }
        None => None,
    };

    // Delegate canonical portfolio validation + terminalq-finance valuation to
    // `terminalq_live::parse_portfolio_json` / `parse_portfolio_json_with_fx`
    // so every live ingest & FX normalization invariant is enforced identically.
    let base_currency_upper = request.currency.trim().to_ascii_uppercase();
    let mut has_mixed_currency = false;
    let mut all_currencies: BTreeSet<String> = BTreeSet::new();
    all_currencies.insert(base_currency_upper.clone());

    let mut canonical_json_holdings = Vec::with_capacity(holding_metas.len());
    let mut holding_asset_class_overrides = BTreeMap::new();
    for (idx, h) in holding_metas.iter().enumerate() {
        let Some(live_asset_class) = map_wire_asset_class_to_live(&h.asset_class) else {
            errors.push(ProblemFieldError::sanitized(
                &format!("holdings[{idx}].asset_class"),
                "invalid_asset_class",
                "Asset class must be one of single_name_equity, equity_etf, fixed_income_etf, bond, or cash.",
            ));
            continue;
        };
        if matches!(
            h.asset_class.as_str(),
            "single_name_equity" | "equity_etf" | "fixed_income_etf" | "bond" | "cash"
        ) {
            holding_asset_class_overrides
                .insert(h.symbol.to_ascii_uppercase(), h.asset_class.clone());
        }
        let row_ccy_upper = h.currency.trim().to_ascii_uppercase();
        if row_ccy_upper != base_currency_upper {
            has_mixed_currency = true;
        }
        all_currencies.insert(row_ccy_upper);

        let mut obj = serde_json::Map::new();
        obj.insert("symbol".to_owned(), serde_json::json!(h.symbol));
        obj.insert("name".to_owned(), serde_json::json!(h.name));
        obj.insert(
            "asset_class".to_owned(),
            serde_json::json!(live_asset_class),
        );
        obj.insert("quantity".to_owned(), serde_json::json!(h.quantity));
        obj.insert("market_value".to_owned(), serde_json::json!(h.market_value));
        obj.insert("currency".to_owned(), serde_json::json!(h.currency));
        if let Some(cb) = h.cost_basis {
            obj.insert("cost_basis".to_owned(), serde_json::json!(cb));
        }
        if let Some(ref sec) = h.sector {
            obj.insert("sector".to_owned(), serde_json::json!(sec));
        }
        canonical_json_holdings.push(serde_json::Value::Object(obj));
    }
    if !errors.is_empty() {
        return Err(PrepareImportError::Validation(errors));
    }

    let canonical_json = serde_json::json!({
        "as_of": request.as_of.trim(),
        "currency": request.currency.trim(),
        "holdings": canonical_json_holdings,
    });
    let canonical_json_str = serde_json::to_string(&canonical_json).map_err(|_| {
        PrepareImportError::Validation(vec![ProblemFieldError::sanitized(
            "$body",
            "invalid_json",
            "A valid JSON request body is required.",
        )])
    })?;

    let effective_risk_band = match single_name_cap_pct {
        Some(cap) if (cap - 10.0).abs() <= 0.05 => RiskBand::Conservative,
        Some(cap) if (cap - 22.0).abs() <= 0.05 => RiskBand::Active,
        _ => RiskBand::Balanced,
    };
    let ingest_options = PortfolioIngestOptions {
        reference_now: now,
        max_bytes: MAX_PORTFOLIO_IMPORT_BODY_BYTES,
        allowed_root: None,
        risk_band: effective_risk_band,
    };

    let mut book = if !has_mixed_currency {
        parse_portfolio_json(&canonical_json_str, &ingest_options)
            .map_err(|err| PrepareImportError::Validation(ingest_error_to_problem_fields(err)))?
    } else {
        // Mixed-currency book (PRD-09 D004 / T908):
        // 1. Validate that all referenced currencies are supported FX currencies (HTTP 400).
        for ccy in &all_currencies {
            if !is_supported_fx_currency(ccy) {
                return Err(PrepareImportError::Validation(vec![
                    ProblemFieldError::sanitized(
                        "currency",
                        "unsupported_currency",
                        safe_validation_message_for_code("unsupported_currency"),
                    ),
                ]));
            }
        }
        // 2. Resolve deterministic FX provider: injected provider (fixture/test) or
        //    opt-in read-only FRED FX behind TERMINALQ_LIVE_OPT_IN. Never substitute 1.0!
        let parsed = if let Some(ref provider) = service.fx_provider {
            parse_portfolio_json_with_fx(&canonical_json_str, &ingest_options, provider.as_ref())
        } else if service.live_deps.opt_in {
            let Some(fred_base_url) = service.adapters_config.fred_base_url.as_deref() else {
                return Err(PrepareImportError::FxUnavailable);
            };
            let http_cfg = HttpClientConfig {
                allow_loopback_http: service.adapters_config.allow_loopback_http
                    || fred_base_url.starts_with("http://127.0.0.1:"),
                ..HttpClientConfig::default()
            };
            let http =
                BoundedHttpClient::new(http_cfg).map_err(|_| PrepareImportError::FxUnavailable)?;
            let currency_refs: Vec<&str> = all_currencies.iter().map(String::as_str).collect();
            let fred_provider = FredFxRateProvider::prefetch_from_http(
                &http,
                fred_base_url,
                DEFAULT_FRED_FX_OBSERVATIONS_PATH,
                service.adapters_config.fred_api_key(),
                &currency_refs,
                Some(request.as_of.trim()),
            )
            .await
            .map_err(|err| {
                if err.http_status() == 503 {
                    PrepareImportError::FxUnavailable
                } else {
                    PrepareImportError::Validation(vec![ProblemFieldError::sanitized(
                        "currency",
                        err.error_code(),
                        safe_validation_message_for_code(err.error_code()),
                    )])
                }
            })?;
            parse_portfolio_json_with_fx(&canonical_json_str, &ingest_options, &fred_provider)
        } else {
            return Err(PrepareImportError::FxUnavailable);
        };

        parsed.map_err(|err| {
            if err.is_fx_rate_unavailable() {
                PrepareImportError::FxUnavailable
            } else {
                PrepareImportError::Validation(ingest_error_to_problem_fields(err))
            }
        })?
    };

    if let Some(tm) = validated_target {
        book = book
            .with_target_mix(tm)
            .map_err(|err| PrepareImportError::Validation(ingest_error_to_problem_fields(err)))?;
    }
    if let Some(wl) = validated_watchlist {
        book = book.with_watchlist(wl);
    }

    Ok(PreparedPortfolioImport {
        account_label: account_label.to_owned(),
        book,
        single_name_cap_pct,
        holding_asset_class_overrides,
        warnings: Vec::new(),
    })
}

fn parse_csv_holdings_for_api(
    csv_text: &str,
    expected_currency: &str,
    expected_as_of: &str,
) -> Result<Vec<NormalizedHoldingMeta>, Vec<ProblemFieldError>> {
    let (headers, rows) = parse_rfc4180_csv(csv_text).map_err(ingest_error_to_problem_fields)?;
    const ALLOWED: &[&str] = &[
        "symbol",
        "name",
        "asset_class",
        "quantity",
        "shares",
        "market_value",
        "last_price",
        "change_bps",
        "currency",
        "as_of",
        "cost_basis",
        "sector",
    ];
    let mut errors = Vec::new();
    let mut col_map: BTreeMap<&str, usize> = BTreeMap::new();
    for (idx, h) in headers.iter().enumerate() {
        let trimmed = h.trim();
        if !ALLOWED.contains(&trimmed) {
            errors.push(ProblemFieldError::sanitized(
                "holdings_csv",
                "unknown_column",
                "CSV contains an unrecognized column header.",
            ));
        } else {
            col_map.insert(trimmed, idx);
        }
    }
    if !col_map.contains_key("symbol") || !col_map.contains_key("asset_class") {
        errors.push(ProblemFieldError::sanitized(
            "holdings_csv",
            "missing_column",
            "CSV must include symbol and asset_class columns.",
        ));
    }
    if !errors.is_empty() {
        return Err(errors);
    }
    if rows.is_empty() || rows.len() > MAX_HOLDINGS_COUNT {
        return Err(vec![ProblemFieldError::sanitized(
            "holdings_csv",
            "invalid_length",
            "CSV must contain between 1 and 500 holding rows.",
        )]);
    }

    let mut out = Vec::with_capacity(rows.len());
    for (idx, row) in rows.iter().enumerate() {
        let cell = |k: &str| col_map.get(k).map(|&c| row[c].trim());
        let symbol = cell("symbol").unwrap_or("");
        let name = cell("name").filter(|s| !s.is_empty()).unwrap_or(symbol);
        let asset_class = cell("asset_class").unwrap_or("");
        let row_currency = cell("currency")
            .filter(|s| !s.is_empty())
            .unwrap_or(expected_currency.trim());
        let row_as_of = cell("as_of").filter(|s| !s.is_empty());
        if let Some(row_date) = row_as_of {
            if row_date != expected_as_of.trim() {
                errors.push(ProblemFieldError::sanitized(
                    "as_of",
                    "mixed_as_of",
                    "CSV row valuation date does not match request as_of date.",
                ));
            }
        }
        let qty_raw = cell("quantity")
            .filter(|s| !s.is_empty())
            .or_else(|| cell("shares").filter(|s| !s.is_empty()));
        let quantity = match qty_raw {
            Some(raw) => match raw.parse::<f64>() {
                Ok(v) if v.is_finite() && v >= 0.0 => v,
                _ => {
                    errors.push(ProblemFieldError::sanitized(
                        &format!("holdings[{idx}].quantity"),
                        "invalid_number",
                        "CSV quantity must be a finite non-negative number.",
                    ));
                    continue;
                }
            },
            None => 0.0,
        };
        let mv_raw = cell("market_value").filter(|s| !s.is_empty());
        let lp_raw = cell("last_price").filter(|s| !s.is_empty());
        let market_value = match mv_raw {
            Some(raw) => match raw.parse::<f64>() {
                Ok(v) if v.is_finite() && v >= 0.0 => v,
                _ => {
                    errors.push(ProblemFieldError::sanitized(
                        &format!("holdings[{idx}].market_value"),
                        "invalid_number",
                        "CSV market_value must be a finite non-negative number.",
                    ));
                    continue;
                }
            },
            None => match (qty_raw, lp_raw) {
                (Some(_), Some(price_str)) => match price_str.parse::<f64>() {
                    Ok(p) if p.is_finite() && p >= 0.0 => quantity * p,
                    _ => {
                        errors.push(ProblemFieldError::sanitized(
                            &format!("holdings[{idx}].last_price"),
                            "invalid_number",
                            "CSV last_price must be a finite non-negative number.",
                        ));
                        continue;
                    }
                },
                _ => {
                    errors.push(ProblemFieldError::sanitized(
                        &format!("holdings[{idx}].market_value"),
                        "missing_valuation",
                        "CSV row must supply market_value or both quantity and last_price.",
                    ));
                    continue;
                }
            },
        };
        let cost_basis = match cell("cost_basis").filter(|s| !s.is_empty()) {
            Some(raw) => match raw.parse::<f64>() {
                Ok(v) if v.is_finite() && v >= 0.0 => Some(v),
                _ => {
                    errors.push(ProblemFieldError::sanitized(
                        &format!("holdings[{idx}].cost_basis"),
                        "invalid_number",
                        "CSV cost_basis must be a finite non-negative number.",
                    ));
                    continue;
                }
            },
            None => None,
        };
        let sector = cell("sector")
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        out.push(NormalizedHoldingMeta {
            symbol: symbol.to_owned(),
            name: name.to_owned(),
            asset_class: asset_class.to_owned(),
            quantity,
            market_value,
            currency: row_currency.to_owned(),
            cost_basis,
            sector,
        });
    }

    if !errors.is_empty() {
        return Err(errors);
    }
    Ok(out)
}

fn compute_wire_cap_status(
    book: &ValidatedPortfolioBook,
    custom_cap_pct: Option<f64>,
) -> PortfolioBookCapStatus {
    if let Some(cap) = custom_cap_pct {
        let mut eligible: Vec<_> = book
            .valued_portfolio
            .holdings
            .iter()
            .filter(|h| h.cap_eligible)
            .collect();
        eligible.sort_by(|a, b| {
            b.weight_tenths_pct
                .cmp(&a.weight_tenths_pct)
                .then_with(|| a.symbol.cmp(&b.symbol))
        });
        let Some(top) = eligible.first() else {
            return PortfolioBookCapStatus {
                status: "not_evaluated".to_owned(),
                text: "No single-name equity holdings subject to concentration cap.".to_owned(),
                symbol: None,
                weight_pct: None,
                cap_pct: None,
                over_pts: None,
            };
        };
        let over_pts = ((top.weight_pct - cap) * 10.0).round() / 10.0;
        let is_over = over_pts > 0.05;
        let cap_display = format_compact_pct(cap);
        let text = if is_over {
            format!(
                "{} {} (+{:.1} pts over {}% cap)",
                top.symbol,
                format_tenths_pct(top.weight_tenths_pct),
                over_pts,
                cap_display
            )
        } else {
            format!(
                "{} {} (inside {}% cap)",
                top.symbol,
                format_tenths_pct(top.weight_tenths_pct),
                cap_display
            )
        };
        return PortfolioBookCapStatus {
            status: if is_over { "over" } else { "inside" }.to_owned(),
            text,
            symbol: Some(top.symbol.clone()),
            weight_pct: Some(top.weight_pct),
            cap_pct: Some(cap),
            over_pts: Some(over_pts),
        };
    }

    match &book.cap_evaluation.book_cap_status {
        Some(primary) => PortfolioBookCapStatus {
            status: match primary.status {
                CapStatusKind::Over => "over".to_owned(),
                CapStatusKind::Inside => "inside".to_owned(),
            },
            text: primary.text.clone(),
            symbol: Some(primary.symbol.clone()),
            weight_pct: Some(primary.weight_pct),
            cap_pct: Some(f64::from(primary.cap_pct)),
            over_pts: Some(primary.over_pts),
        },
        None => PortfolioBookCapStatus {
            status: "not_evaluated".to_owned(),
            text: "No single-name equity holdings subject to concentration cap.".to_owned(),
            symbol: None,
            weight_pct: None,
            cap_pct: None,
            over_pts: None,
        },
    }
}

fn map_wire_asset_class_to_live(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "single_name_equity" => Some("single_name_equity"),
        "equity_etf" | "broad_market_etf" => Some("broad_market_etf"),
        "fixed_income_etf" | "bond" => Some("fixed_income_etf"),
        "cash" => Some("cash"),
        _ => None,
    }
}

fn asset_class_wire_str(ac: AssetClass) -> &'static str {
    match ac {
        AssetClass::SingleNameEquity => "single_name_equity",
        AssetClass::BroadMarketEtf => "equity_etf",
        AssetClass::FixedIncomeEtf => "fixed_income_etf",
        AssetClass::Cash => "cash",
    }
}

fn format_compact_pct(val: f64) -> String {
    if (val - val.round()).abs() < 1e-6 {
        format!("{}", val.round() as i64)
    } else {
        format!("{val:.1}")
    }
}

fn is_valid_portfolio_symbol(value: &str) -> bool {
    let bytes = value.as_bytes();
    (1..=16).contains(&bytes.len())
        && bytes[0].is_ascii_uppercase()
        && bytes[1..].iter().all(|&b| {
            b.is_ascii_uppercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
        })
}

fn ingest_error_to_problem_fields(error: IngestError) -> Vec<ProblemFieldError> {
    match error {
        IngestError::PayloadTooLarge { .. } => vec![ProblemFieldError::sanitized(
            "$body",
            "payload_too_large",
            "Portfolio payload exceeds the maximum permitted byte limit.",
        )],
        IngestError::InvalidUtf8 { .. } => vec![ProblemFieldError::sanitized(
            "$body",
            "invalid_utf8",
            "Portfolio payload must be valid UTF-8.",
        )],
        IngestError::MalformedCsv { .. } => vec![ProblemFieldError::sanitized(
            "holdings_csv",
            "malformed_csv",
            "CSV holdings payload does not conform to RFC 4180 syntax.",
        )],
        IngestError::MalformedJson { .. } => vec![ProblemFieldError::sanitized(
            "$body",
            "invalid_json",
            "A valid JSON request body is required.",
        )],
        IngestError::ValidationFailed { issues } => {
            let mut out = Vec::with_capacity(issues.len());
            for issue in issues {
                let safe_msg = safe_validation_message_for_code(&issue.code);
                out.push(ProblemFieldError::sanitized(
                    &issue.field,
                    &issue.code,
                    safe_msg,
                ));
            }
            if out.is_empty() {
                out.push(ProblemFieldError::sanitized(
                    "$body",
                    "validation_failed",
                    "Portfolio validation failed.",
                ));
            }
            out
        }
        IngestError::Finance(_) => vec![ProblemFieldError::sanitized(
            "holdings",
            "invalid_valuation",
            "Portfolio holdings failed deterministic valuation checks.",
        )],
        IngestError::SymlinkEscape { .. } | IngestError::Io { .. } => {
            vec![ProblemFieldError::sanitized(
                "$body",
                "invalid_input",
                "Portfolio input could not be validated.",
            )]
        }
    }
}

fn safe_validation_message_for_code(code: &str) -> &'static str {
    match code {
        "mixed_currency" => {
            "All holdings in an imported portfolio must share one ISO 4217 currency."
        }
        "unsupported_currency" => {
            "Currency is not supported for deterministic ISO 4217 FX normalization."
        }
        "fx_rate_unavailable" => "Required live FX rate is unavailable.",
        "invalid_currency" => "Currency must be a valid 3-letter uppercase ISO 4217 code.",
        "future_as_of" => "Valuation as_of date must not be in the future.",
        "invalid_as_of" | "mixed_as_of" => {
            "Valuation as_of must be a valid YYYY-MM-DD calendar date."
        }
        "duplicate_symbol" => "Holdings must not contain duplicate ticker symbols.",
        "invalid_symbol" => "Ticker symbol must match uppercase contract symbol syntax.",
        "invalid_asset_class" => {
            "Asset class must be one of single_name_equity, equity_etf, fixed_income_etf, bond, or cash."
        }
        "target_mix_sum_out_of_tolerance" => {
            "Target mix percentages must sum to 100.0 within +/- 0.1 points."
        }
        "out_of_range" | "negative_number" | "non_finite_number" => {
            "Numeric field is outside accepted finite bounds."
        }
        "missing_valuation" => "Each holding must supply market_value or quantity and last_price.",
        "empty_holdings" => "Portfolio must contain at least one holding.",
        _ => "Field failed portfolio validation rules.",
    }
}

/// Canonical JSON encoding of `Option<ExpectedRevision>` so `None`,
/// `Some(FitsU64(v))`, and `Some(AboveU64)` produce distinct idempotency hashes.
pub(crate) fn expected_revision_fingerprint_value(
    expected: Option<ExpectedRevision>,
) -> serde_json::Value {
    match expected {
        None => serde_json::Value::Null,
        Some(ExpectedRevision::FitsU64(v)) => serde_json::json!({ "u64": v }),
        Some(ExpectedRevision::AboveU64) => serde_json::json!({ "above_u64": true }),
    }
}

fn compute_import_fingerprint(
    owner_principal_id: &str,
    request: &PortfolioImportWireRequest,
    book_sha256: &str,
    target_room_id: &str,
) -> String {
    let payload = serde_json::json!({
        "version": "terminalq-api-portfolio-import-v2",
        "owner_principal_id": owner_principal_id,
        "source_format": match request.source_format {
            PortfolioIngestFormat::Json => "json",
            PortfolioIngestFormat::Csv => "csv",
        },
        "account_label": request.account_label.trim(),
        "book_sha256": book_sha256,
        "target_room_id": target_room_id,
        "provider_binding_id": request.provider_binding_id.as_deref(),
        "single_name_cap_pct_bits": request
            .target_mix
            .as_ref()
            .and_then(|tm| tm.single_name_cap_pct)
            .map(f64::to_bits),
        "expected_revision": expected_revision_fingerprint_value(request.expected_revision),
    });
    let bytes = serde_json::to_vec(&payload).unwrap_or_default();
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    hex_lower(&hasher.finalize())
}

fn derive_short_hex(owner: &str, idem_key: &str, digest: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(owner.as_bytes());
    hasher.update(b"|");
    hasher.update(idem_key.as_bytes());
    hasher.update(b"|");
    hasher.update(digest.as_bytes());
    hex_lower(&hasher.finalize())[..16].to_owned()
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

// ============================================================================
// Query String Parsing & Strict Duplicate-Key JSON Parser
// ============================================================================

fn parse_latest_import_query(
    query: Option<&str>,
) -> Result<Option<String>, Vec<ProblemFieldError>> {
    let Some(raw) = query else {
        return Ok(None);
    };
    let mut binding_id: Option<String> = None;
    let mut seen = BTreeSet::new();
    for pair in raw.split('&') {
        if pair.is_empty() {
            continue;
        }
        let Some((key, val)) = pair.split_once('=') else {
            return Err(vec![ProblemFieldError::sanitized(
                "$query",
                "invalid_query",
                "Query parameter syntax is invalid.",
            )]);
        };
        if !seen.insert(key) {
            return Err(vec![ProblemFieldError::sanitized(
                key,
                "duplicate_parameter",
                "Duplicate query parameters are not permitted.",
            )]);
        }
        if key != "provider_binding_id" {
            return Err(vec![ProblemFieldError::sanitized(
                "$query",
                "unknown_parameter",
                "Unrecognized query parameter for this operation.",
            )]);
        }
        if !is_contract_identifier(val) {
            return Err(vec![ProblemFieldError::sanitized(
                "provider_binding_id",
                "invalid_identifier",
                "Provider binding identifier must match the contract identifier pattern.",
            )]);
        }
        binding_id = Some(val.to_owned());
    }
    Ok(binding_id)
}

fn parse_provider_status_query(
    query: Option<&str>,
) -> Result<(Option<LiveProviderKind>, Option<LiveProviderStatus>), Vec<ProblemFieldError>> {
    let Some(raw) = query else {
        return Ok((None, None));
    };
    let mut kind: Option<LiveProviderKind> = None;
    let mut status: Option<LiveProviderStatus> = None;
    let mut seen = BTreeSet::new();
    for pair in raw.split('&') {
        if pair.is_empty() {
            continue;
        }
        let Some((key, val)) = pair.split_once('=') else {
            return Err(vec![ProblemFieldError::sanitized(
                "$query",
                "invalid_query",
                "Query parameter syntax is invalid.",
            )]);
        };
        if !seen.insert(key) {
            return Err(vec![ProblemFieldError::sanitized(
                key,
                "duplicate_parameter",
                "Duplicate query parameters are not permitted.",
            )]);
        }
        match key {
            "provider_kind" => {
                let parsed = match val {
                    "local_portfolio" => LiveProviderKind::LocalPortfolio,
                    "market_quotes" => LiveProviderKind::MarketQuotes,
                    "macro_fred" => LiveProviderKind::MacroFred,
                    "sec_edgar" => LiveProviderKind::SecEdgar,
                    "local_anvil" => LiveProviderKind::LocalAnvil,
                    _ => {
                        return Err(vec![ProblemFieldError::sanitized(
                            "provider_kind",
                            "invalid_enum",
                            "Provider kind must be a recognized live provider category.",
                        )]);
                    }
                };
                kind = Some(parsed);
            }
            "status" => {
                let parsed = match val {
                    "healthy" => LiveProviderStatus::Healthy,
                    "stale" => LiveProviderStatus::Stale,
                    "degraded" => LiveProviderStatus::Degraded,
                    "unconfigured" => LiveProviderStatus::Unconfigured,
                    "unavailable" => LiveProviderStatus::Unavailable,
                    _ => {
                        return Err(vec![ProblemFieldError::sanitized(
                            "status",
                            "invalid_enum",
                            "Provider status must be healthy, stale, degraded, unconfigured, or unavailable.",
                        )]);
                    }
                };
                status = Some(parsed);
            }
            _ => {
                return Err(vec![ProblemFieldError::sanitized(
                    "$query",
                    "unknown_parameter",
                    "Unrecognized query parameter for this operation.",
                )]);
            }
        }
    }
    Ok((kind, status))
}

struct StrictNoDuplicateKeys;

impl<'de> Deserialize<'de> for StrictNoDuplicateKeys {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct NoDupVisitor;

        impl<'de> Visitor<'de> for NoDupVisitor {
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

        deserializer.deserialize_any(NoDupVisitor)
    }
}

/// Strictly parses a bounded JSON body, rejecting duplicate object keys at any
/// nesting depth and mapping every parse error to HTTP `400 ValidationProblem`
/// (never HTTP `422`).
pub(crate) fn parse_strict_json_body<T: DeserializeOwned>(
    instance: &str,
    body: Result<Bytes, BytesRejection>,
    max_bytes: usize,
) -> Result<T, Response> {
    let bytes = match body {
        Ok(b) => b,
        Err(rejection) => {
            if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
                return Err(validation_no_store(
                    instance,
                    "$body",
                    "payload_too_large",
                    "Request body exceeds the maximum permitted byte limit.",
                ));
            }
            return Err(validation_no_store(
                instance,
                "$body",
                "invalid_json",
                "A valid JSON request body is required.",
            ));
        }
    };
    if bytes.is_empty() {
        return Err(validation_no_store(
            instance,
            "$body",
            "invalid_json",
            "A valid JSON request body is required.",
        ));
    }
    if bytes.len() > max_bytes {
        return Err(validation_no_store(
            instance,
            "$body",
            "payload_too_large",
            "Request body exceeds the maximum permitted byte limit.",
        ));
    }
    if let Err(error) = serde_json::from_slice::<StrictNoDuplicateKeys>(&bytes) {
        if error.to_string().contains("duplicate_json_key") {
            return Err(validation_no_store(
                instance,
                "$body",
                "duplicate_key",
                "Request JSON must not contain duplicate object keys.",
            ));
        }
        return Err(validation_no_store(
            instance,
            "$body",
            "invalid_json",
            "A valid JSON request body is required.",
        ));
    }
    match serde_json::from_slice::<T>(&bytes) {
        Ok(parsed) => Ok(parsed),
        Err(error) => {
            let text = error.to_string();
            if text.contains(INVALID_REVISION_MARKER) {
                return Err(validation_no_store(
                    instance,
                    "expected_revision",
                    "invalid_type",
                    "Expected revision must be a non-negative integer when present.",
                ));
            }
            if text.contains(INVALID_SOURCE_FORMAT_MARKER) {
                return Err(validation_no_store(
                    instance,
                    "source_format",
                    "invalid_enum",
                    "Source format must be json or csv.",
                ));
            }
            if text.contains(INVALID_HOLDINGS_MARKER) {
                return Err(validation_no_store(
                    instance,
                    "holdings",
                    "invalid_type",
                    "Holdings must be a JSON array when present.",
                ));
            }
            if text.contains(INVALID_HOLDINGS_CSV_MARKER) {
                return Err(validation_no_store(
                    instance,
                    "holdings_csv",
                    "invalid_type",
                    "Holdings CSV must be a string when present.",
                ));
            }
            if text.contains(INVALID_TARGET_MIX_MARKER) {
                return Err(validation_no_store(
                    instance,
                    "target_mix",
                    "invalid_type",
                    "Target mix must be a JSON object when present.",
                ));
            }
            if text.contains(INVALID_WATCHLIST_MARKER) {
                return Err(validation_no_store(
                    instance,
                    "watchlist",
                    "invalid_type",
                    "Watchlist must be a JSON array when present.",
                ));
            }
            if text.contains(INVALID_IDEMPOTENCY_KEY_MARKER) {
                return Err(validation_no_store(
                    instance,
                    "idempotency_key",
                    "invalid_type",
                    "Idempotency key must be a string when present.",
                ));
            }
            Err(validation_no_store(
                instance,
                "$body",
                "invalid_json",
                "A valid JSON request body is required.",
            ))
        }
    }
}

pub(crate) fn json_no_store(status: StatusCode, value: impl Serialize) -> Response {
    let mut response = routes::json_response(status, value);
    apply_no_store_headers(&mut response);
    response
}

pub(crate) fn validation_no_store(
    instance: &str,
    field: &'static str,
    code: &'static str,
    message: &'static str,
) -> Response {
    let mut response = routes::validation(instance, field, code, message);
    apply_no_store_headers(&mut response);
    response
}

#[cfg(all(test, unix))]
mod fred_key_file_tests {
    use super::*;
    use std::fs;
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt, symlink};

    #[test]
    fn fred_key_file_loads_private_single_line_and_rejects_unsafe_paths() {
        let dir = std::env::temp_dir().join(format!(
            "tq-fred-key-test-{}",
            crate::auth::random_token(12).expect("token")
        ));
        fs::create_dir(&dir).expect("mkdir");

        let secret = "fred_synthetic_test_value_123456";
        let key_path = dir.join("fred.key");
        let mut f = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&key_path)
            .expect("create key");
        writeln!(f, "{secret}").expect("write key");

        let auth = load_fred_auth_from_path(&key_path).expect("valid key file");
        assert!(matches!(
            &auth,
            ProviderAuth::QueryParam { name, value } if name == "api_key" && value == secret
        ));
        let dbg = format!("{auth:?}");
        assert!(!dbg.contains(secret), "Debug output must redact secret");

        let cfg = LiveObservationAdaptersConfig {
            opt_in: true,
            fred_base_url: Some("https://api.stlouisfed.org".to_owned()),
            fred_auth: auth,
            ..Default::default()
        };
        assert_eq!(cfg.fred_api_key(), Some(secret));

        let env_path = dir.join(".env");
        let mut ef = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&env_path)
            .expect("create .env");
        writeln!(ef, "{secret}").expect("write .env");
        assert!(load_fred_auth_from_path(&env_path).is_err());

        let link = dir.join("fred.link");
        symlink(&key_path, &link).expect("symlink");
        assert!(load_fred_auth_from_path(&link).is_err());

        fs::set_permissions(&key_path, fs::Permissions::from_mode(0o644)).expect("chmod");
        assert!(load_fred_auth_from_path(&key_path).is_err());
        fs::set_permissions(&key_path, fs::Permissions::from_mode(0o600)).expect("chmod 600");

        for bad in ["", "\n", "a\nb\n", "leading space\n"] {
            fs::write(&key_path, bad).expect("write bad");
            assert!(load_fred_auth_from_path(&key_path).is_err());
        }

        fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn fred_macro_reports_configured_unavailable_before_first_observation() {
        let now = DateTime::<Utc>::from(SystemTime::now());
        let cfg = LiveObservationAdaptersConfig {
            opt_in: true,
            fred_base_url: Some("https://api.stlouisfed.org".to_owned()),
            ..Default::default()
        };
        let reg = LiveProviderRegistryState::default();
        let inputs = build_default_provider_inputs(
            Mode::Live,
            &LiveDependencies::default(),
            &cfg,
            None,
            &reg,
            now,
        );
        let evaluated = evaluate_live_providers(&inputs, &BTreeMap::new(), now).expect("eval");
        let fred = evaluated
            .iter()
            .find(|p| p.provider_id == "fred_macro")
            .expect("fred_macro row");
        assert!(fred.configured);
        assert_eq!(fred.status, LiveProviderStatus::Unavailable);
        assert_eq!(
            fred.diagnostic_code.as_deref(),
            Some("provider_not_yet_observed")
        );
    }

    #[test]
    fn fred_explicit_config_disable_overrides_env_key_and_url() {
        let dir = std::env::temp_dir().join(format!(
            "tq-fred-disable-test-{}",
            crate::auth::random_token(12).expect("token")
        ));
        fs::create_dir(&dir).expect("mkdir");
        let key_path = dir.join("fred.key");
        let mut f = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&key_path)
            .expect("create key");
        writeln!(f, "fred_synthetic_test_value_123456").expect("write key");

        let mut cfg = LiveObservationAdaptersConfig {
            opt_in: true,
            ..Default::default()
        };
        apply_fred_env_overrides(
            &mut cfg,
            true,
            Some("https://api.stlouisfed.org"),
            Some(&key_path),
        );
        assert_eq!(cfg.fred_base_url, None);
        assert_eq!(cfg.fred_auth, ProviderAuth::None);

        apply_fred_env_overrides(&mut cfg, false, None, Some(&key_path));
        assert_eq!(
            cfg.fred_base_url.as_deref(),
            Some("https://api.stlouisfed.org")
        );
        assert_eq!(cfg.fred_api_key(), Some("fred_synthetic_test_value_123456"));

        fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn bls_bea_eia_key_files_load_redacted_and_respect_explicit_disable() {
        let dir = std::env::temp_dir().join(format!(
            "tq-gov-macro-keys-{}",
            crate::auth::random_token(12).expect("token")
        ));
        fs::create_dir(&dir).expect("mkdir");

        let make_key = |filename: &str, val: &str| {
            let p = dir.join(filename);
            let mut f = fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&p)
                .expect("create key");
            writeln!(f, "{val}").expect("write key");
            p
        };
        let bls_path = make_key("bls.key", "bls_synthetic_key_01");
        let bea_path = make_key("bea.key", "bea_synthetic_key_01");
        let eia_path = make_key("eia.key", "eia_synthetic_key_01");

        let mut cfg = LiveObservationAdaptersConfig {
            opt_in: true,
            ..Default::default()
        };
        apply_gov_macro_key_overrides(
            &mut cfg,
            true,
            true,
            true,
            Some(&bls_path),
            Some(&bea_path),
            Some(&eia_path),
        );
        assert_eq!(cfg.bls_api_key(), None);
        assert!(cfg.bls_disabled);
        assert_eq!(cfg.bea_api_key(), None);
        assert_eq!(cfg.eia_api_key(), None);

        apply_gov_macro_key_overrides(
            &mut cfg,
            false,
            false,
            false,
            Some(&bls_path),
            Some(&bea_path),
            Some(&eia_path),
        );
        assert_eq!(cfg.bls_api_key(), Some("bls_synthetic_key_01"));
        assert!(!cfg.bls_disabled);
        assert_eq!(cfg.bea_api_key(), Some("bea_synthetic_key_01"));
        assert_eq!(cfg.eia_api_key(), Some("eia_synthetic_key_01"));

        let dbg = format!("{cfg:?}");
        assert!(!dbg.contains("bls_synthetic_key_01"));
        assert!(!dbg.contains("bea_synthetic_key_01"));
        assert!(!dbg.contains("eia_synthetic_key_01"));

        // Bad permissions fail closed without affecting valid peers.
        fs::set_permissions(&bea_path, fs::Permissions::from_mode(0o644)).expect("chmod");
        apply_gov_macro_key_overrides(
            &mut cfg,
            false,
            false,
            false,
            Some(&bls_path),
            Some(&bea_path),
            Some(&eia_path),
        );
        assert_eq!(cfg.bls_api_key(), Some("bls_synthetic_key_01"));
        assert!(!cfg.bls_disabled);
        assert_eq!(cfg.bea_api_key(), None);
        assert_eq!(cfg.eia_api_key(), Some("eia_synthetic_key_01"));

        // Bad BLS key file sets bls_disabled so callers cannot fall back to keyless mode.
        fs::set_permissions(&bls_path, fs::Permissions::from_mode(0o644)).expect("chmod bls");
        apply_gov_macro_key_overrides(&mut cfg, false, false, false, Some(&bls_path), None, None);
        assert_eq!(cfg.bls_api_key(), None);
        assert!(cfg.bls_disabled);

        fs::remove_dir_all(&dir).expect("cleanup");
    }
}
