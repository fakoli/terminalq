//! Isolated deterministic synthetic qualification harness exercising production
//! database, migration, auth, authorization, scheduling, tool brokerage,
//! event persistence, REST and SSE paths.

use crate::fixtures::{
    FixedUtcClock, FixtureError, QualificationFixture, SYNTHETIC_BOOTSTRAP_VALUE, SYNTHETIC_HOST,
    SYNTHETIC_ORIGIN, ScriptedToolBroker, SyntheticPrincipal, SyntheticRoomSeed, ToolBrokerError,
    ToolCallRequest, ToolInvocationRecord, canonical_json_bytes, canonical_sha256,
    canonicalize_json, validate_canonical_utc_timestamp,
};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, COOKIE, HOST, ORIGIN, SET_COOKIE};
use axum::http::{HeaderMap, Method, Request, Response, StatusCode};
use chrono::{DateTime, Utc};
use http_body_util::BodyExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::SqlitePool;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use terminalq_api::auth::AuthState;
use terminalq_api::config::{AppConfig, Mode, env_home};
use terminalq_api::health::{APPLICATION_VERSION, HealthReport, HealthStatus, LiveDependencies};
use terminalq_api::server::{
    ServerError, ServerServices, bind, initialize_services_with_ownership_and_preferences,
    router_with_auth_and_services, serve_on_with_auth_and_services,
};
use terminalq_api::sse::{SseService, UtcClock};
use terminalq_api::submission::SubmissionResult;
use terminalq_domain::identity::{Principal, PrincipalId};
use terminalq_domain::room::{Room, RoomId};
use terminalq_runtime::adapters::ScriptedAdapter;
use terminalq_runtime::clock::ScriptedClock;
use terminalq_runtime::ids::ScriptedIdentifiers;
use terminalq_runtime::submission::ProgressSchedule;
use terminalq_runtime::synthetic::{
    ScriptedScheduler, SyntheticError, SyntheticPlan, SyntheticRun, SyntheticRuntime,
};
use terminalq_store::STORE_SCHEMA_VERSION;
use terminalq_store::events::EventStore;
use terminalq_store::migrations;
use terminalq_store::preferences::PreferenceStore;
use terminalq_store::startup::{acquire_local_ownership, open_local};
use terminalq_store::tx::AtomicMutationStore;
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tower::ServiceExt;

const MAX_JSON_BODY_BYTES: usize = 2 * 1024 * 1024;
const MAX_SSE_BUFFER_BYTES: usize = 2 * 1024 * 1024;
const DEFAULT_SSE_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_HEARTBEAT_INTERVAL: Duration = Duration::from_millis(50);

/// Error returned by the synthetic qualification harness.
#[derive(Debug)]
pub enum HarnessError {
    Isolation(String),
    Io(std::io::Error),
    Store(String),
    Server(ServerError),
    Fixture(FixtureError),
    Runtime(SyntheticError),
    ToolBroker(ToolBrokerError),
    Http(String),
    Sse(String),
    Timeout(String),
    UnexpectedStatus {
        operation: &'static str,
        status: StatusCode,
        body: Value,
    },
}

impl fmt::Display for HarnessError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Isolation(detail) => {
                write!(formatter, "qualification isolation failure: {detail}")
            }
            Self::Io(error) => write!(formatter, "qualification I/O error: {error}"),
            Self::Store(detail) => write!(formatter, "qualification store error: {detail}"),
            Self::Server(error) => write!(formatter, "qualification server error: {error}"),
            Self::Fixture(error) => error.fmt(formatter),
            Self::Runtime(error) => write!(formatter, "synthetic runtime error: {error}"),
            Self::ToolBroker(error) => error.fmt(formatter),
            Self::Http(detail) => write!(formatter, "qualification HTTP error: {detail}"),
            Self::Sse(detail) => write!(formatter, "qualification SSE error: {detail}"),
            Self::Timeout(detail) => write!(formatter, "qualification timeout: {detail}"),
            Self::UnexpectedStatus {
                operation,
                status,
                body,
            } => write!(
                formatter,
                "unexpected HTTP status {status} during {operation}: {body}"
            ),
        }
    }
}

impl std::error::Error for HarnessError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Server(error) => Some(error),
            Self::Fixture(error) => Some(error),
            Self::Runtime(error) => Some(error),
            Self::ToolBroker(error) => Some(error),
            _ => None,
        }
    }
}

impl From<std::io::Error> for HarnessError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<ServerError> for HarnessError {
    fn from(error: ServerError) -> Self {
        Self::Server(error)
    }
}

impl From<FixtureError> for HarnessError {
    fn from(error: FixtureError) -> Self {
        Self::Fixture(error)
    }
}

impl From<SyntheticError> for HarnessError {
    fn from(error: SyntheticError) -> Self {
        Self::Runtime(error)
    }
}

impl From<ToolBrokerError> for HarnessError {
    fn from(error: ToolBrokerError) -> Self {
        Self::ToolBroker(error)
    }
}

/// Controls how staged Night Wire submissions synchronize before finalization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmissionSchedule {
    /// Finalizes staged submissions immediately with zero sleep delay.
    Immediate,
    /// Holds staged submissions until [`SyntheticQualificationHarness::release_progress_gate`].
    Gated,
}

/// Configuration for booting a [`SyntheticQualificationHarness`].
#[derive(Debug, Clone)]
pub struct HarnessConfig {
    pub bootstrap_secret: String,
    pub host: String,
    pub origin: String,
    pub submission_schedule: SubmissionSchedule,
    pub sse_timeout: Duration,
    /// Heartbeat cadence used by
    /// [`SyntheticQualificationHarness::configured_deterministic_sse_service`]
    /// (a standalone replay/heartbeat `SseService` over the migrated SQLite
    /// `EventStore` with a detached `EventHub`). HTTP router SSE streams
    /// (`PrincipalClient::open_sse_stream`, `bind_loopback_server`) continue to
    /// use production `ServerServices`'s 15s wall-clock `SseService` wired to
    /// `EventDispatcher`.
    pub heartbeat_interval: Duration,
}

impl Default for HarnessConfig {
    fn default() -> Self {
        Self {
            bootstrap_secret: SYNTHETIC_BOOTSTRAP_VALUE.to_owned(),
            host: SYNTHETIC_HOST.to_owned(),
            origin: SYNTHETIC_ORIGIN.to_owned(),
            submission_schedule: SubmissionSchedule::Immediate,
            sse_timeout: DEFAULT_SSE_TIMEOUT,
            heartbeat_interval: DEFAULT_HEARTBEAT_INTERVAL,
        }
    }
}

impl HarnessConfig {
    pub fn with_gated_submissions(mut self) -> Self {
        self.submission_schedule = SubmissionSchedule::Gated;
        self
    }

    pub fn with_bootstrap_secret(mut self, secret: impl Into<String>) -> Self {
        self.bootstrap_secret = secret.into();
        self
    }

    pub fn with_sse_timeout(mut self, timeout: Duration) -> Self {
        self.sse_timeout = timeout;
        self
    }

    /// Sets the heartbeat cadence for
    /// [`SyntheticQualificationHarness::configured_deterministic_sse_service`].
    /// Must be non-zero; HTTP router SSE streams remain on production
    /// `ServerServices`'s 15s wall-clock `SseService`.
    pub fn with_heartbeat_interval(mut self, interval: Duration) -> Self {
        self.heartbeat_interval = interval;
        self
    }
}

/// Temporary, private, file-backed demo home completely isolated from the
/// operator's `~/.terminalq-standalone` and from live storage.
#[derive(Debug)]
pub struct IsolatedDemoHome {
    temp_root: PathBuf,
    config: AppConfig,
}

impl Drop for IsolatedDemoHome {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.temp_root);
    }
}

impl IsolatedDemoHome {
    /// Creates a brand-new isolated demo layout with private permissions (`0700`/`0600`)
    /// so production `HealthReport::for_config` reports `Ready` and `synthetic_isolated: true`.
    pub fn create() -> Result<Self, HarnessError> {
        let temp_root = create_unique_private_temp_dir()?;
        let result = (|| -> Result<AppConfig, HarnessError> {
            let home = temp_root.join("home");
            create_private_dir(&home)?;
            assert_disjoint_from_env_home(&home)?;

            let config = AppConfig::new(&home, Mode::Synthetic);
            for root in [&config.synthetic_root, &config.live_root] {
                create_private_dir(root)?;
                for leaf in ["data", "cache", "runtime"] {
                    create_private_dir(&root.join(leaf))?;
                }
            }
            write_private_file(
                &config.synthetic_root.join("config.toml"),
                "mode = \"synthetic\"\n",
            )?;
            write_private_file(&config.live_root.join("config.toml"), "mode = \"live\"\n")?;
            let env_marker = format!(
                "{{\"application_version\":\"{}\",\"schema_version\":{},\"default_mode\":\"synthetic\"}}\n",
                APPLICATION_VERSION, STORE_SCHEMA_VERSION
            );
            write_private_file(&config.home.join("environment.json"), &env_marker)?;

            if !config.modes_are_isolated()
                || !config.modes_are_physically_isolated()
                || !config.state_paths_are_safe()
            {
                return Err(HarnessError::Isolation(
                    "isolated qualification home failed safety or physical isolation checks"
                        .to_owned(),
                ));
            }
            Ok(config)
        })();
        match result {
            Ok(config) => Ok(Self { temp_root, config }),
            Err(error) => {
                let _ = fs::remove_dir_all(&temp_root);
                Err(error)
            }
        }
    }

    pub const fn config(&self) -> &AppConfig {
        &self.config
    }

    pub fn home_path(&self) -> &Path {
        &self.config.home
    }

    pub fn store_path(&self) -> PathBuf {
        self.config.store_path()
    }

    pub fn live_store_path(&self) -> PathBuf {
        self.config.live_root.join("store.sqlite3")
    }
}

/// Parsed JSON HTTP response returned by [`PrincipalClient`].
#[derive(Debug, Clone)]
pub struct HttpJsonResponse {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Value,
}

/// One decoded SSE frame read from the live HTTP `text/event-stream` response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedSseFrame {
    pub id: Option<i64>,
    pub event: String,
    pub data: Value,
}

/// Streaming handle over an authenticated `/api/v1/rooms/{room_id}/events` response.
pub struct SseStreamHandle {
    body: Body,
    buffer: String,
    eof: bool,
}

impl SseStreamHandle {
    /// Reads the next complete SSE frame within `timeout`.
    pub async fn next_frame(&mut self, timeout: Duration) -> Result<ParsedSseFrame, HarnessError> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if let Some(raw_frame) = take_next_sse_block(&mut self.buffer) {
                if let Some(parsed) = parse_sse_frame(&raw_frame)? {
                    return Ok(parsed);
                }
                continue;
            }
            if self.eof {
                if !self.buffer.trim().is_empty() {
                    return Err(HarnessError::Sse(
                        "SSE stream closed with an incomplete trailing frame".to_owned(),
                    ));
                }
                return Err(HarnessError::Sse(
                    "SSE stream closed before the expected frame arrived".to_owned(),
                ));
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Err(HarnessError::Timeout(
                    "timed out waiting for SSE frame".to_owned(),
                ));
            }
            let frame_result = tokio::time::timeout(remaining, self.body.frame())
                .await
                .map_err(|_| HarnessError::Timeout("timed out waiting for SSE frame".to_owned()))?;
            match frame_result {
                Some(Ok(frame)) => {
                    if let Ok(data) = frame.into_data() {
                        let text = std::str::from_utf8(&data).map_err(|error| {
                            HarnessError::Sse(format!("SSE chunk is not valid UTF-8: {error}"))
                        })?;
                        if self.buffer.len() + text.len() > MAX_SSE_BUFFER_BYTES {
                            return Err(HarnessError::Sse(
                                "SSE frame buffer exceeded maximum safe size".to_owned(),
                            ));
                        }
                        self.buffer.push_str(text);
                    }
                }
                Some(Err(error)) => {
                    return Err(HarnessError::Sse(format!("SSE body read error: {error}")));
                }
                None => {
                    self.eof = true;
                }
            }
        }
    }

    /// Collects `count` raw SSE frames (including heartbeats or resets).
    pub async fn collect_frames(
        &mut self,
        count: usize,
        timeout: Duration,
    ) -> Result<Vec<ParsedSseFrame>, HarnessError> {
        let deadline = tokio::time::Instant::now() + timeout;
        let mut frames = Vec::with_capacity(count);
        while frames.len() < count {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Err(HarnessError::Timeout(format!(
                    "timed out after collecting {}/{} SSE frames",
                    frames.len(),
                    count
                )));
            }
            frames.push(self.next_frame(remaining).await?);
        }
        Ok(frames)
    }

    /// Collects `count` durable domain event frames, skipping transient `heartbeat` frames.
    pub async fn collect_domain_events(
        &mut self,
        count: usize,
        timeout: Duration,
    ) -> Result<Vec<ParsedSseFrame>, HarnessError> {
        let deadline = tokio::time::Instant::now() + timeout;
        let mut events = Vec::with_capacity(count);
        while events.len() < count {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Err(HarnessError::Timeout(format!(
                    "timed out after collecting {}/{} SSE domain events",
                    events.len(),
                    count
                )));
            }
            let frame = self.next_frame(remaining).await?;
            if frame.event == "heartbeat" {
                continue;
            }
            events.push(frame);
        }
        Ok(events)
    }
}

/// Production HTTP/SSE client bound to one synthetic principal and real Axum router.
#[derive(Clone)]
pub struct PrincipalClient {
    principal: SyntheticPrincipal,
    router: Router,
    host: String,
    origin: String,
    cookie: Option<String>,
    session: Option<Value>,
}

impl PrincipalClient {
    /// Exchanges the one-time bootstrap secret via production `POST /api/v1/session/bootstrap`,
    /// verifies `tq_session` cookie security attributes, and retains the cookie.
    pub async fn bootstrap(&mut self, secret: &str) -> Result<HttpJsonResponse, HarnessError> {
        let response = self
            .request_json(
                Method::POST,
                "/api/v1/session/bootstrap",
                Some(json!({ "secret": secret })),
                false,
            )
            .await?;
        if response.status == StatusCode::OK {
            let set_cookie = response
                .headers
                .get(SET_COOKIE)
                .and_then(|value| value.to_str().ok())
                .ok_or_else(|| {
                    HarnessError::Http(
                        "bootstrap succeeded without returning a Set-Cookie header".to_owned(),
                    )
                })?;
            let cache_control = response
                .headers
                .get(CACHE_CONTROL)
                .and_then(|value| value.to_str().ok());
            if cache_control != Some("no-store") {
                return Err(HarnessError::Http(
                    "bootstrap response missing Cache-Control: no-store".to_owned(),
                ));
            }
            let cookie_pair =
                validate_bootstrap_set_cookie(set_cookie, &response.body.to_string())?;
            self.cookie = Some(cookie_pair);
            self.session = Some(response.body.clone());
        }
        Ok(response)
    }

    pub const fn principal(&self) -> SyntheticPrincipal {
        self.principal
    }

    pub fn cookie(&self) -> Option<&str> {
        self.cookie.as_deref()
    }

    pub const fn session(&self) -> Option<&Value> {
        self.session.as_ref()
    }

    /// Dispatches an arbitrary raw HTTP request through the production Axum router.
    pub async fn send(&self, request: Request<Body>) -> Result<Response<Body>, HarnessError> {
        self.router
            .clone()
            .oneshot(request)
            .await
            .map_err(|error| HarnessError::Http(format!("router dispatch failed: {error}")))
    }

    /// Sends a JSON request with loopback `Host`/`Origin` headers and optional session cookie.
    pub async fn request_json(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
        include_cookie: bool,
    ) -> Result<HttpJsonResponse, HarnessError> {
        let mut builder = Request::builder()
            .method(method.clone())
            .uri(path)
            .header(HOST, &self.host);
        if method != Method::GET {
            builder = builder.header(ORIGIN, &self.origin);
        }
        if include_cookie {
            if let Some(cookie) = self.cookie.as_deref() {
                builder = builder.header(COOKIE, cookie);
            }
        }
        let request = match body {
            Some(payload) => {
                let encoded = serde_json::to_vec(&payload)
                    .map_err(|error| HarnessError::Http(error.to_string()))?;
                builder
                    .header(CONTENT_TYPE, "application/json")
                    .body(Body::from(encoded))
                    .map_err(|error| HarnessError::Http(error.to_string()))?
            }
            None => builder
                .body(Body::empty())
                .map_err(|error| HarnessError::Http(error.to_string()))?,
        };
        let response = self.send(request).await?;
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = to_bytes(response.into_body(), MAX_JSON_BODY_BYTES)
            .await
            .map_err(|error| HarnessError::Http(error.to_string()))?;
        let parsed: Value = serde_json::from_slice(&bytes).map_err(|error| {
            HarnessError::Http(format!(
                "response body from {path} was not valid JSON ({status}): {error}"
            ))
        })?;
        Ok(HttpJsonResponse {
            status,
            headers,
            body: parsed,
        })
    }

    pub async fn get_health(&self) -> Result<HttpJsonResponse, HarnessError> {
        self.request_json(Method::GET, "/api/v1/health", None, false)
            .await
    }

    pub async fn get_session(&self) -> Result<HttpJsonResponse, HarnessError> {
        self.request_json(Method::GET, "/api/v1/session", None, true)
            .await
    }

    pub async fn get_session_unauthenticated(&self) -> Result<HttpJsonResponse, HarnessError> {
        self.request_json(Method::GET, "/api/v1/session", None, false)
            .await
    }

    pub async fn get_preferences(&self) -> Result<HttpJsonResponse, HarnessError> {
        self.request_json(Method::GET, "/api/v1/preferences", None, true)
            .await
    }

    pub async fn put_preferences(
        &self,
        last_selected_room_id: Option<&str>,
        expected_revision: Option<i64>,
    ) -> Result<HttpJsonResponse, HarnessError> {
        let mut payload = serde_json::Map::new();
        payload.insert(
            "last_selected_room_id".to_owned(),
            match last_selected_room_id {
                Some(room_id) => Value::String(room_id.to_owned()),
                None => Value::Null,
            },
        );
        if let Some(revision) = expected_revision {
            payload.insert("expected_revision".to_owned(), json!(revision));
        }
        self.request_json(
            Method::PUT,
            "/api/v1/preferences",
            Some(Value::Object(payload)),
            true,
        )
        .await
    }

    pub async fn get_room_snapshot(&self, room_id: &str) -> Result<HttpJsonResponse, HarnessError> {
        self.request_json(
            Method::GET,
            &format!("/api/v1/rooms/{room_id}/snapshot"),
            None,
            true,
        )
        .await
    }

    pub async fn submit_night_wire(
        &self,
        room_id: &str,
        prompt: &str,
        idempotency_key: &str,
        expected_revision: Option<u64>,
    ) -> Result<HttpJsonResponse, HarnessError> {
        let mut payload = serde_json::Map::new();
        payload.insert("prompt".to_owned(), json!(prompt));
        payload.insert("idempotency_key".to_owned(), json!(idempotency_key));
        if let Some(revision) = expected_revision {
            payload.insert("expected_revision".to_owned(), json!(revision));
        }
        self.request_json(
            Method::POST,
            &format!("/api/v1/rooms/{room_id}/submissions"),
            Some(Value::Object(payload)),
            true,
        )
        .await
    }

    /// Spawns a Night Wire submission task so gated tests can observe staged
    /// progress over SSE or SQLite before releasing the progress gate.
    pub fn spawn_night_wire_submission(
        &self,
        room_id: impl Into<String>,
        prompt: impl Into<String>,
        idempotency_key: impl Into<String>,
        expected_revision: Option<u64>,
    ) -> JoinHandle<Result<HttpJsonResponse, HarnessError>> {
        let client = self.clone();
        let room_id = room_id.into();
        let prompt = prompt.into();
        let idempotency_key = idempotency_key.into();
        tokio::spawn(async move {
            client
                .submit_night_wire(&room_id, &prompt, &idempotency_key, expected_revision)
                .await
        })
    }

    /// Opens the raw HTTP response for `/api/v1/rooms/{room_id}/events` so
    /// callers can inspect error statuses (401/403/404/400) as well as streams.
    pub async fn open_sse_response(
        &self,
        room_id: &str,
        last_event_id: Option<&str>,
        include_cookie: bool,
    ) -> Result<Response<Body>, HarnessError> {
        let mut builder = Request::builder()
            .method(Method::GET)
            .uri(format!("/api/v1/rooms/{room_id}/events"))
            .header(HOST, &self.host);
        if include_cookie {
            if let Some(cookie) = self.cookie.as_deref() {
                builder = builder.header(COOKIE, cookie);
            }
        }
        if let Some(cursor) = last_event_id {
            builder = builder.header("Last-Event-ID", cursor);
        }
        let request = builder
            .body(Body::empty())
            .map_err(|error| HarnessError::Sse(error.to_string()))?;
        self.send(request).await
    }

    /// Opens an authenticated SSE stream and validates its `text/event-stream` contract headers.
    pub async fn open_sse_stream(
        &self,
        room_id: &str,
        last_event_id: Option<&str>,
    ) -> Result<SseStreamHandle, HarnessError> {
        let response = self.open_sse_response(room_id, last_event_id, true).await?;
        let status = response.status();
        if status != StatusCode::OK {
            let bytes = to_bytes(response.into_body(), MAX_JSON_BODY_BYTES)
                .await
                .map_err(|error| HarnessError::Sse(error.to_string()))?;
            let body = serde_json::from_slice(&bytes)
                .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
            return Err(HarnessError::UnexpectedStatus {
                operation: "open_sse_stream",
                status,
                body,
            });
        }
        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok());
        if content_type != Some("text/event-stream") {
            return Err(HarnessError::Sse(format!(
                "expected Content-Type: text/event-stream, got {content_type:?}"
            )));
        }
        let cache_control = response
            .headers()
            .get(CACHE_CONTROL)
            .and_then(|value| value.to_str().ok());
        if cache_control != Some("no-store") {
            return Err(HarnessError::Sse(
                "SSE response missing Cache-Control: no-store".to_owned(),
            ));
        }
        Ok(SseStreamHandle {
            body: response.into_body(),
            buffer: String::new(),
            eof: false,
        })
    }
}

/// Handle for a real loopback `127.0.0.1:<ephemeral>` Axum server bound by the harness.
pub struct LoopbackServerHandle {
    addr: SocketAddr,
    task: Option<JoinHandle<Result<(), ServerError>>>,
}

impl Drop for LoopbackServerHandle {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

impl LoopbackServerHandle {
    pub const fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub async fn shutdown(mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
            let _ = task.await;
        }
    }
}

/// End-to-end isolated synthetic qualification environment backed by real
/// migrated file-backed SQLite storage, production services and injected seams.
///
/// Field drop order is deliberate: `services` (stopping the dispatcher and
/// releasing store ownership), `preferences`, `event_store`, and `pool` are
/// dropped before `home` cleans up the temporary directory.
pub struct SyntheticQualificationHarness {
    services: ServerServices,
    preferences: PreferenceStore,
    event_store: EventStore,
    pool: SqlitePool,
    progress_gate: Option<Arc<Notify>>,
    principals: BTreeMap<String, SyntheticPrincipal>,
    heartbeat_timestamp: DateTime<Utc>,
    schema_version: u32,
    config: HarnessConfig,
    home: IsolatedDemoHome,
}

impl SyntheticQualificationHarness {
    /// Boots a clean isolated demo home, runs production migrations to
    /// `STORE_SCHEMA_VERSION`, seeds synthetic principals and rooms, and starts
    /// production `ServerServices` over the single coordinated SQLite pool.
    pub async fn boot(
        fixture: &QualificationFixture,
        config: HarnessConfig,
    ) -> Result<Self, HarnessError> {
        if config.heartbeat_interval.is_zero() {
            return Err(HarnessError::Fixture(FixtureError::InvalidFixture(
                "heartbeat_interval must be positive".to_owned(),
            )));
        }
        let home = IsolatedDemoHome::create()?;
        let store_path = home.store_path();
        let ownership = acquire_local_ownership(&store_path)
            .map_err(|error| HarnessError::Store(error.to_string()))?;
        let pool = open_local(&store_path, true)
            .await
            .map_err(|error| HarnessError::Store(error.to_string()))?;

        let inspection = migrations::inspect(&pool)
            .await
            .map_err(|error| HarnessError::Store(error.to_string()))?;
        if inspection.version != STORE_SCHEMA_VERSION {
            pool.close().await;
            return Err(HarnessError::Store(format!(
                "expected migrated schema version {}, found {}",
                STORE_SCHEMA_VERSION, inspection.version
            )));
        }

        let preferences = PreferenceStore::new(pool.clone());
        let prepared = match initialize_services_with_ownership_and_preferences(
            home.config(),
            Arc::new(ownership),
            preferences.clone(),
        )
        .await
        {
            Ok(prepared) => prepared,
            Err(error) => {
                drop(preferences);
                pool.close().await;
                return Err(error.into());
            }
        };

        let seeded = async {
            let mut principals = BTreeMap::new();
            let mut domain_principals = BTreeMap::new();
            for principal in &fixture.principals {
                if principals.contains_key(principal.principal_id) {
                    return Err(HarnessError::Fixture(FixtureError::InvalidFixture(
                        format!("duplicate synthetic principal {:?}", principal.principal_id),
                    )));
                }
                let domain_principal = principal.domain_principal()?;
                seed_principal(&pool, *principal).await?;
                principals.insert(principal.principal_id.to_owned(), *principal);
                domain_principals.insert(principal.principal_id.to_owned(), domain_principal);
            }

            let mut seeded_rooms = BTreeSet::new();
            for room_seed in &fixture.rooms {
                if !seeded_rooms.insert(room_seed.room_id.clone()) {
                    return Err(HarnessError::Fixture(FixtureError::InvalidFixture(
                        format!("duplicate synthetic room {:?}", room_seed.room_id),
                    )));
                }
                seed_room(&pool, room_seed, &domain_principals).await?;
            }
            Ok(principals)
        }
        .await;
        let principals = match seeded {
            Ok(principals) => principals,
            Err(error) => {
                drop(prepared);
                drop(preferences);
                pool.close().await;
                return Err(error);
            }
        };

        let mut services = prepared.start_dispatcher();
        let progress_gate = match config.submission_schedule {
            SubmissionSchedule::Immediate => {
                services = services
                    .with_progress_schedule(ProgressSchedule::ObservationWindow(Duration::ZERO));
                None
            }
            SubmissionSchedule::Gated => {
                let gate = Arc::new(Notify::new());
                services =
                    services.with_progress_schedule(ProgressSchedule::Gate(Arc::clone(&gate)));
                Some(gate)
            }
        };

        let report = HealthReport::for_config(home.config(), &LiveDependencies::default());
        if report.status != HealthStatus::Ok || !report.synthetic_isolated {
            drop(services);
            drop(preferences);
            pool.close().await;
            return Err(HarnessError::Isolation(format!(
                "isolated synthetic harness health is not ready: {report:?}"
            )));
        }
        if home.live_store_path().exists() {
            drop(services);
            drop(preferences);
            pool.close().await;
            return Err(HarnessError::Isolation(
                "live store must never be created during synthetic qualification".to_owned(),
            ));
        }

        let event_store = EventStore::new(pool.clone());
        Ok(Self {
            services,
            preferences,
            event_store,
            pool,
            progress_gate,
            principals,
            heartbeat_timestamp: fixture.heartbeat_timestamp,
            schema_version: inspection.version,
            config,
            home,
        })
    }

    pub const fn app_config(&self) -> &AppConfig {
        self.home.config()
    }

    pub fn home_path(&self) -> &Path {
        self.home.home_path()
    }

    pub fn store_path(&self) -> PathBuf {
        self.home.store_path()
    }

    pub fn live_store_path(&self) -> PathBuf {
        self.home.live_store_path()
    }

    pub const fn schema_version(&self) -> u32 {
        self.schema_version
    }

    pub const fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    pub const fn services(&self) -> &ServerServices {
        &self.services
    }

    pub fn mutations(&self) -> &AtomicMutationStore {
        self.services.mutations()
    }

    pub const fn preferences(&self) -> &PreferenceStore {
        &self.preferences
    }

    pub const fn event_store(&self) -> &EventStore {
        &self.event_store
    }

    /// Releases one gated Night Wire submission so it proceeds from durable
    /// staged progress to finalization.
    pub fn release_progress_gate(&self) -> bool {
        if let Some(gate) = self.progress_gate.as_ref() {
            gate.notify_one();
            true
        } else {
            false
        }
    }

    /// Builds an unbootstrapped [`PrincipalClient`] wired to the production Axum router.
    pub fn client_for(&self, principal: SyntheticPrincipal) -> PrincipalClient {
        let auth = AuthState::from_bootstrap_secret_for_principal(
            &self.config.bootstrap_secret,
            Mode::Synthetic,
            principal.session_principal(),
        );
        let router = router_with_auth_and_services(
            self.home.config().clone(),
            LiveDependencies::default(),
            auth,
            self.services.clone(),
        );
        PrincipalClient {
            principal,
            router,
            host: self.config.host.clone(),
            origin: self.config.origin.clone(),
            cookie: None,
            session: None,
        }
    }

    /// Creates a [`PrincipalClient`] and completes real one-time bootstrap exchange.
    pub async fn authenticated_client(
        &self,
        principal: SyntheticPrincipal,
    ) -> Result<PrincipalClient, HarnessError> {
        let mut client = self.client_for(principal);
        let response = client.bootstrap(&self.config.bootstrap_secret).await?;
        if response.status != StatusCode::OK {
            return Err(HarnessError::UnexpectedStatus {
                operation: "bootstrap",
                status: response.status,
                body: response.body,
            });
        }
        Ok(client)
    }

    /// Binds a real loopback `127.0.0.1:0` HTTP listener serving the production
    /// Axum router over this isolated demo store (reusable by TCP/browser suites).
    pub async fn bind_loopback_server(
        &self,
        principal: SyntheticPrincipal,
    ) -> Result<(LoopbackServerHandle, String), HarnessError> {
        let (listener, addr) = bind(0).await?;
        let secret = self.config.bootstrap_secret.clone();
        let auth = AuthState::from_bootstrap_secret_for_principal(
            &secret,
            Mode::Synthetic,
            principal.session_principal(),
        );
        let config = self.home.config().clone();
        let services = self.services.clone();
        let task = tokio::spawn(async move {
            serve_on_with_auth_and_services(
                listener,
                config,
                LiveDependencies::default(),
                auth,
                services,
            )
            .await
        });
        Ok((
            LoopbackServerHandle {
                addr,
                task: Some(task),
            },
            secret,
        ))
    }

    /// Creates a standalone production `SseService` over the same isolated
    /// migrated SQLite `EventStore` using this harness's configured
    /// deterministic heartbeat clock (`fixture.heartbeat_timestamp`) and
    /// cadence (`config.heartbeat_interval`).
    ///
    /// Note: this service uses its own detached `EventHub` (it does not receive
    /// live `EventDispatcher` pushes); HTTP router SSE streams via
    /// [`PrincipalClient::open_sse_stream`] and [`Self::bind_loopback_server`]
    /// use production `ServerServices`'s 15s wall-clock `SseService`.
    pub fn configured_deterministic_sse_service(&self) -> Result<SseService, HarnessError> {
        self.deterministic_sse_service(
            Arc::new(FixedUtcClock::new(self.heartbeat_timestamp)),
            self.config.heartbeat_interval,
        )
    }

    /// Creates a standalone production `SseService` over the same isolated
    /// migrated SQLite `EventStore` with an injected deterministic [`UtcClock`]
    /// and positive cadence (`heartbeat_interval > Duration::ZERO`).
    ///
    /// This service owns a detached `EventHub` for replay and heartbeat
    /// verification; live `EventDispatcher` pushes flow only through the
    /// router-mounted `ServerServices` `SseService`.
    pub fn deterministic_sse_service(
        &self,
        clock: Arc<dyn UtcClock>,
        heartbeat_interval: Duration,
    ) -> Result<SseService, HarnessError> {
        if heartbeat_interval.is_zero() {
            return Err(HarnessError::Fixture(FixtureError::InvalidFixture(
                "heartbeat_interval must be positive".to_owned(),
            )));
        }
        Ok(SseService::with_timing(
            self.event_store.clone(),
            heartbeat_interval,
            clock,
        ))
    }

    /// Runs `SyntheticRuntime` with injected clock, identifiers, scheduler and
    /// scripted adapter against the live coordinated `AtomicMutationStore`.
    pub async fn run_scripted_runtime(
        &self,
        plan: SyntheticPlan,
        clock: ScriptedClock,
        ids: ScriptedIdentifiers,
        scheduler: ScriptedScheduler,
        adapter: ScriptedAdapter,
    ) -> Result<SyntheticRun, HarnessError> {
        let run = SyntheticRuntime::new(
            self.services.mutations().clone(),
            clock,
            ids,
            scheduler,
            adapter,
        )
        .run(plan)
        .await?;
        Ok(run)
    }

    /// Authorizes and invokes one scripted tool call using live SQLite membership
    /// plus production `terminalq-domain` authorization checks.
    pub async fn invoke_tool(
        &self,
        broker: &mut ScriptedToolBroker,
        request: ToolCallRequest,
    ) -> Result<ToolInvocationRecord, HarnessError> {
        let principal = self
            .principals
            .get(&request.actor_principal_id)
            .copied()
            .ok_or_else(|| {
                ToolBrokerError::Unauthorized(format!(
                    "unknown synthetic principal {:?}",
                    request.actor_principal_id
                ))
            })?
            .domain_principal()?;
        let room = self.load_authorized_domain_room(&request.room_id).await?;
        Ok(broker.invoke(&principal, &room, request)?)
    }

    /// Reads canonical durable event envelopes for `room_id` directly from the
    /// migrated SQLite store.
    pub async fn durable_event_envelopes(&self, room_id: &str) -> Result<Vec<Value>, HarnessError> {
        let room_id =
            RoomId::parse(room_id).map_err(|error| HarnessError::Store(error.to_string()))?;
        let events = self
            .services
            .mutations()
            .committed_events(&room_id, 0)
            .await
            .map_err(|error| HarnessError::Store(error.to_string()))?;
        events
            .iter()
            .map(|event| {
                event
                    .envelope()
                    .map(|value| canonicalize_json(&value))
                    .map_err(|error| HarnessError::Store(error.to_string()))
            })
            .collect()
    }

    /// Stops background dispatch, closes the coordinated SQLite pool, and
    /// releases exclusive ownership before cleaning up the isolated temp home.
    pub async fn shutdown(self) -> Result<(), HarnessError> {
        let Self {
            home,
            pool,
            services,
            preferences,
            event_store,
            ..
        } = self;
        drop(services);
        drop(preferences);
        drop(event_store);
        pool.close().await;
        drop(home);
        Ok(())
    }

    async fn load_authorized_domain_room(&self, room_id: &str) -> Result<Room, HarnessError> {
        let owner_id: Option<String> =
            sqlx::query_scalar("SELECT owner_principal_id FROM rooms WHERE id = ?")
                .bind(room_id)
                .fetch_optional(&self.pool)
                .await
                .map_err(|error| HarnessError::Store(error.to_string()))?;
        let Some(owner_id) = owner_id else {
            return Err(HarnessError::ToolBroker(ToolBrokerError::Unauthorized(
                format!("room {room_id:?} does not exist"),
            )));
        };
        let member_rows: Vec<String> = sqlx::query_scalar(
            "SELECT principal_id FROM room_members WHERE room_id = ? ORDER BY principal_id",
        )
        .bind(room_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|error| HarnessError::Store(error.to_string()))?;

        let owner_principal = self
            .principals
            .get(&owner_id)
            .copied()
            .ok_or_else(|| {
                HarnessError::Store(format!("room owner {owner_id:?} not registered in harness"))
            })?
            .domain_principal()?;
        let parsed_room_id =
            RoomId::parse(room_id).map_err(|error| HarnessError::Store(error.to_string()))?;
        let members = member_rows
            .into_iter()
            .map(|id| {
                PrincipalId::parse(id).map_err(|error| HarnessError::Store(error.to_string()))
            })
            .collect::<Result<Vec<_>, _>>()?;
        Room::new(parsed_room_id, &owner_principal, members)
            .map_err(|error| HarnessError::Store(error.to_string()))
    }
}

/// Canonical deterministic qualification outcome suitable for cross-run equality
/// checks without comparing raw SQLite database file bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanonicalQualificationOutcome {
    pub schema_version: u32,
    pub health: Value,
    pub authenticated_principal: Value,
    pub preferences: Value,
    pub synthetic_runtime: Value,
    pub scripted_room_sse_events: Vec<ParsedSseFrame>,
    pub night_wire_submission: SubmissionResult,
    pub night_wire_snapshot: Value,
    pub night_wire_sse_events: Vec<ParsedSseFrame>,
    pub night_wire_heartbeat: ParsedSseFrame,
    pub night_wire_durable_events: Vec<Value>,
    pub tool_invocations: Vec<ToolInvocationRecord>,
}

impl CanonicalQualificationOutcome {
    pub fn canonical_json_bytes(&self) -> Result<Vec<u8>, HarnessError> {
        canonical_json_bytes(self).map_err(|error| HarnessError::Http(error.to_string()))
    }

    pub fn canonical_sha256(&self) -> Result<String, HarnessError> {
        canonical_sha256(self).map_err(|error| HarnessError::Http(error.to_string()))
    }
}

/// Runs one complete, isolated qualification pass from fresh state across
/// database migration, auth bootstrap, preferences, live SSE + `SyntheticRuntime`,
/// scripted tool brokerage, Night Wire REST submission, snapshot, and SSE replay.
pub async fn execute_qualification_run(
    fixture: QualificationFixture,
    config: HarnessConfig,
) -> Result<CanonicalQualificationOutcome, HarnessError> {
    let sse_timeout = config.sse_timeout;
    let harness = SyntheticQualificationHarness::boot(&fixture, config).await?;
    let outcome = execute_qualification_on_harness(&harness, fixture, sse_timeout, None).await;
    let shutdown = harness.shutdown().await;
    let outcome = outcome?;
    shutdown?;
    Ok(outcome)
}

/// Runs the canonical qualification workflow on an already-booted
/// [`SyntheticQualificationHarness`], optionally reusing a raw health JSON
/// payload already retrieved over the loopback listener.
pub(crate) async fn execute_qualification_on_harness(
    harness: &SyntheticQualificationHarness,
    mut fixture: QualificationFixture,
    sse_timeout: Duration,
    preverified_health: Option<&Value>,
) -> Result<CanonicalQualificationOutcome, HarnessError> {
    let owner_principal = fixture
        .principals
        .first()
        .copied()
        .ok_or_else(|| FixtureError::InvalidFixture("fixture has no principals".to_owned()))?;
    let owner = harness.authenticated_client(owner_principal).await?;

    // 1. Health & migration contract check (strip temp-path-derived `instance_id`
    //    after verifying it is a 16-hex identifier).
    let canonical_health = match preverified_health {
        Some(raw_health) => canonical_health_report(raw_health)?,
        None => {
            let health_resp = owner.get_health().await?;
            if health_resp.status != StatusCode::OK {
                return Err(HarnessError::UnexpectedStatus {
                    operation: "get_health",
                    status: health_resp.status,
                    body: health_resp.body,
                });
            }
            canonical_health_report(&health_resp.body)?
        }
    };

    // 2. Authenticated session check.
    let session_resp = owner.get_session().await?;
    if session_resp.status != StatusCode::OK {
        return Err(HarnessError::UnexpectedStatus {
            operation: "get_session",
            status: session_resp.status,
            body: session_resp.body,
        });
    }
    let canonical_principal = canonical_session_identity(&session_resp.body)?;

    // 3. Preferences read + update + read via REST.
    let initial_prefs = owner.get_preferences().await?;
    if initial_prefs.status != StatusCode::OK {
        return Err(HarnessError::UnexpectedStatus {
            operation: "get_preferences",
            status: initial_prefs.status,
            body: initial_prefs.body,
        });
    }
    let initial_revision = initial_prefs.body["revision"].as_i64().ok_or_else(|| {
        HarnessError::Http("preferences response missing integer revision".to_owned())
    })?;
    let updated_prefs = owner
        .put_preferences(Some(&fixture.submission.room_id), Some(initial_revision))
        .await?;
    if updated_prefs.status != StatusCode::OK {
        return Err(HarnessError::UnexpectedStatus {
            operation: "put_preferences",
            status: updated_prefs.status,
            body: updated_prefs.body,
        });
    }
    let canonical_preferences = canonical_preferences_state(&updated_prefs.body)?;

    // 4. Open live SSE stream on the scripted room BEFORE executing `SyntheticRuntime`
    //    so real `EventDispatcher` push delivery is verified end to end.
    let scripted_room_id = fixture.synthetic_plan.room_id.clone();
    let expected_scripted_events = fixture.synthetic_plan.jobs.len();
    let mut live_scripted_sse = owner.open_sse_stream(&scripted_room_id, None).await?;
    let synthetic_run = harness
        .run_scripted_runtime(
            fixture.synthetic_plan,
            fixture.clock,
            fixture.identifiers,
            fixture.scheduler,
            fixture.adapter,
        )
        .await?;
    let scripted_room_sse_events = live_scripted_sse
        .collect_domain_events(expected_scripted_events, sse_timeout)
        .await?
        .into_iter()
        .map(canonicalize_sse_frame)
        .collect::<Vec<_>>();
    drop(live_scripted_sse);

    // 5. Authorized scripted tool brokerage (enforce full consumption of scripted IDs & timestamps).
    let mut tool_invocations = Vec::with_capacity(fixture.tool_requests.len());
    for request in fixture.tool_requests {
        let record = harness
            .invoke_tool(&mut fixture.tool_broker, request)
            .await?;
        tool_invocations.push(record);
    }
    fixture.tool_broker.ensure_consumed()?;

    // 6. Night Wire REST submission, authoritative snapshot, SSE replay and durable event check.
    let submission_resp = owner
        .submit_night_wire(
            &fixture.submission.room_id,
            &fixture.submission.prompt,
            &fixture.submission.idempotency_key,
            fixture.submission.expected_revision,
        )
        .await?;
    if submission_resp.status != StatusCode::OK {
        return Err(HarnessError::UnexpectedStatus {
            operation: "submit_night_wire",
            status: submission_resp.status,
            body: submission_resp.body,
        });
    }
    let night_wire_submission: SubmissionResult = serde_json::from_value(submission_resp.body)
        .map_err(|error| HarnessError::Http(format!("invalid SubmissionResult: {error}")))?;

    let snapshot_resp = owner.get_room_snapshot(&fixture.submission.room_id).await?;
    if snapshot_resp.status != StatusCode::OK {
        return Err(HarnessError::UnexpectedStatus {
            operation: "get_room_snapshot",
            status: snapshot_resp.status,
            body: snapshot_resp.body,
        });
    }
    let night_wire_snapshot = canonicalize_json(&snapshot_resp.body);
    let night_wire_durable_events = harness
        .durable_event_envelopes(&fixture.submission.room_id)
        .await?;

    let mut night_wire_sse = owner
        .open_sse_stream(&fixture.submission.room_id, None)
        .await?;
    let night_wire_sse_events = night_wire_sse
        .collect_domain_events(night_wire_durable_events.len(), sse_timeout)
        .await?
        .into_iter()
        .map(canonicalize_sse_frame)
        .collect::<Vec<_>>();
    drop(night_wire_sse);

    // 7. Deterministic SSE heartbeat frame via configured clock and cadence.
    let head_seq = match night_wire_durable_events.last() {
        Some(last) => last["room_seq"].as_i64().ok_or_else(|| {
            HarnessError::Store("last durable event missing integer room_seq".to_owned())
        })?,
        None => 0,
    };
    let head_cursor = head_seq.to_string();
    let deterministic_sse = harness.configured_deterministic_sse_service()?;
    let owner_id = owner_principal.principal_id()?;
    let night_wire_room_id = RoomId::parse(&fixture.submission.room_id)
        .map_err(|error| HarnessError::Store(error.to_string()))?;
    let mut heartbeat_stream = deterministic_sse
        .subscribe(&owner_id, &night_wire_room_id, Some(&head_cursor))
        .await
        .map_err(|error| HarnessError::Sse(error.to_string()))?;
    let raw_heartbeat = tokio::time::timeout(sse_timeout, heartbeat_stream.next_frame())
        .await
        .map_err(|_| {
            HarnessError::Timeout("timed out waiting for deterministic heartbeat".to_owned())
        })?
        .ok_or_else(|| {
            HarnessError::Sse("deterministic heartbeat stream closed unexpectedly".to_owned())
        })?;
    drop(heartbeat_stream);
    let encoded_heartbeat = raw_heartbeat.encode();
    let trimmed_heartbeat = encoded_heartbeat.strip_suffix("\n\n").ok_or_else(|| {
        HarnessError::Sse("deterministic heartbeat frame missing blank-line terminator".to_owned())
    })?;
    let night_wire_heartbeat = parse_sse_frame(trimmed_heartbeat)?
        .map(canonicalize_sse_frame)
        .ok_or_else(|| HarnessError::Sse("deterministic heartbeat frame was empty".to_owned()))?;
    if night_wire_heartbeat.event != "heartbeat" {
        return Err(HarnessError::Sse(format!(
            "expected heartbeat control frame at head cursor {head_cursor}, got {:?}",
            night_wire_heartbeat.event
        )));
    }

    let schema_version = harness.schema_version();
    let synthetic_runtime = canonicalize_json(
        &serde_json::to_value(&synthetic_run)
            .map_err(|error| HarnessError::Http(error.to_string()))?,
    );

    Ok(CanonicalQualificationOutcome {
        schema_version,
        health: canonical_health,
        authenticated_principal: canonical_principal,
        preferences: canonical_preferences,
        synthetic_runtime,
        scripted_room_sse_events,
        night_wire_submission,
        night_wire_snapshot,
        night_wire_sse_events,
        night_wire_heartbeat,
        night_wire_durable_events,
        tool_invocations,
    })
}

fn canonicalize_sse_frame(frame: ParsedSseFrame) -> ParsedSseFrame {
    ParsedSseFrame {
        id: frame.id,
        event: frame.event,
        data: canonicalize_json(&frame.data),
    }
}

fn canonical_health_report(value: &Value) -> Result<Value, HarnessError> {
    let instance_id = value["instance_id"]
        .as_str()
        .ok_or_else(|| HarnessError::Http("health report missing instance_id".to_owned()))?;
    if instance_id.len() != 16 || !instance_id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(HarnessError::Http(format!(
            "health report instance_id is malformed: {instance_id:?}"
        )));
    }
    Ok(canonicalize_json(&json!({
        "status": value["status"],
        "mode": value["mode"],
        "app_version": value["app_version"],
        "schema_version": value["schema_version"],
        "startup_stage": value["startup_stage"],
        "synthetic": value["synthetic"],
        "live_configured": value["live_configured"],
        "domain_model_version": value["domain_model_version"],
        "store_configured": value["store_configured"],
        "synthetic_isolated": value["synthetic_isolated"],
        "remediation": value["remediation"],
    })))
}

fn validate_bootstrap_set_cookie(
    set_cookie: &str,
    response_body_json: &str,
) -> Result<String, HarnessError> {
    let (cookie_pair, rest) = set_cookie.split_once(';').unwrap_or((set_cookie, ""));
    let cookie_pair = cookie_pair.trim();
    let Some(credential) = cookie_pair.strip_prefix("tq_session=") else {
        return Err(HarnessError::Http(
            "bootstrap Set-Cookie header must set the tq_session cookie".to_owned(),
        ));
    };
    if credential.is_empty() || credential.chars().any(char::is_whitespace) {
        return Err(HarnessError::Http(
            "tq_session cookie must carry a non-empty opaque credential".to_owned(),
        ));
    }
    let attributes: BTreeSet<&str> = rest
        .split(';')
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
        .collect();
    for required in ["HttpOnly", "SameSite=Strict", "Path=/api/v1"] {
        if !attributes.contains(required) {
            return Err(HarnessError::Http(format!(
                "tq_session cookie missing required security attribute: {required}"
            )));
        }
    }
    if response_body_json.contains(credential) {
        return Err(HarnessError::Isolation(
            "session JSON leaked the tq_session cookie credential".to_owned(),
        ));
    }
    Ok(cookie_pair.to_owned())
}

fn canonical_session_identity(value: &Value) -> Result<Value, HarnessError> {
    let session_id = value["session_id"]
        .as_str()
        .ok_or_else(|| HarnessError::Http("session response missing session_id".to_owned()))?;
    if !session_id.starts_with("ses_") || session_id.len() <= 4 {
        return Err(HarnessError::Http(format!(
            "session response has malformed session_id: {session_id:?}"
        )));
    }
    let issued_at = value["issued_at"]
        .as_str()
        .ok_or_else(|| HarnessError::Http("session response missing issued_at".to_owned()))?;
    let expires_at = value["expires_at"]
        .as_str()
        .ok_or_else(|| HarnessError::Http("session response missing expires_at".to_owned()))?;
    let issued_at = validate_canonical_utc_timestamp(issued_at)?;
    let expires_at = validate_canonical_utc_timestamp(expires_at)?;
    if expires_at <= issued_at {
        return Err(HarnessError::Http(
            "session expires_at must be strictly after issued_at".to_owned(),
        ));
    }
    Ok(canonicalize_json(&json!({
        "principal": value["principal"],
        "mode": value["mode"],
    })))
}

fn canonical_preferences_state(value: &Value) -> Result<Value, HarnessError> {
    let updated_at = value["updated_at"]
        .as_str()
        .ok_or_else(|| HarnessError::Http("preferences response missing updated_at".to_owned()))?;
    validate_canonical_utc_timestamp(updated_at)?;
    Ok(canonicalize_json(&json!({
        "principal_id": value["principal_id"],
        "last_selected_room_id": value["last_selected_room_id"],
        "last_selected_status": value["last_selected_status"],
        "unavailable_notice": value["unavailable_notice"],
        "revision": value["revision"],
    })))
}

async fn seed_principal(
    pool: &SqlitePool,
    principal: SyntheticPrincipal,
) -> Result<(), HarnessError> {
    sqlx::query(
        "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at) \
         VALUES (?, ?, ?, ?)",
    )
    .bind(principal.principal_id)
    .bind(principal.kind)
    .bind(principal.display_name)
    .bind(crate::fixtures::SYNTHETIC_CREATED_AT)
    .execute(pool)
    .await
    .map_err(|error| HarnessError::Store(error.to_string()))?;

    let persisted_kind: String = sqlx::query_scalar("SELECT kind FROM principals WHERE id = ?")
        .bind(principal.principal_id)
        .fetch_one(pool)
        .await
        .map_err(|error| HarnessError::Store(error.to_string()))?;
    if persisted_kind != principal.kind {
        return Err(HarnessError::Store(format!(
            "principal {:?} kind mismatch: expected {:?}, persisted {:?}",
            principal.principal_id, principal.kind, persisted_kind
        )));
    }
    Ok(())
}

async fn seed_room(
    pool: &SqlitePool,
    seed: &SyntheticRoomSeed,
    principals: &BTreeMap<String, Principal>,
) -> Result<(), HarnessError> {
    validate_canonical_utc_timestamp(&seed.created_at)?;
    let owner = principals.get(&seed.owner_principal_id).ok_or_else(|| {
        FixtureError::InvalidFixture(format!(
            "room {} owner {} is not declared in fixture principals",
            seed.room_id, seed.owner_principal_id
        ))
    })?;
    let room_id = RoomId::parse(&seed.room_id)
        .map_err(|error| FixtureError::InvalidFixture(error.to_string()))?;

    sqlx::query(
        "INSERT OR IGNORE INTO rooms (id, owner_principal_id, title, created_at) \
         VALUES (?, ?, ?, ?)",
    )
    .bind(&seed.room_id)
    .bind(&seed.owner_principal_id)
    .bind(&seed.title)
    .bind(&seed.created_at)
    .execute(pool)
    .await
    .map_err(|error| HarnessError::Store(error.to_string()))?;

    let persisted_owner: String =
        sqlx::query_scalar("SELECT owner_principal_id FROM rooms WHERE id = ?")
            .bind(&seed.room_id)
            .fetch_one(pool)
            .await
            .map_err(|error| HarnessError::Store(error.to_string()))?;
    if persisted_owner != seed.owner_principal_id {
        return Err(HarnessError::Store(format!(
            "room {:?} owner mismatch: expected {:?}, persisted {:?}",
            seed.room_id, seed.owner_principal_id, persisted_owner
        )));
    }

    let mut member_ids = Vec::new();
    let mut seen = BTreeSet::new();
    seen.insert(seed.owner_principal_id.clone());
    member_ids.push(owner.id().clone());

    for member_id in &seed.member_principal_ids {
        if !seen.insert(member_id.clone()) {
            continue;
        }
        let parsed = PrincipalId::parse(member_id)
            .map_err(|error| FixtureError::InvalidFixture(error.to_string()))?;
        sqlx::query(
            "INSERT OR IGNORE INTO room_members (room_id, principal_id, role) \
             VALUES (?, ?, 'member')",
        )
        .bind(&seed.room_id)
        .bind(member_id)
        .execute(pool)
        .await
        .map_err(|error| HarnessError::Store(error.to_string()))?;
        member_ids.push(parsed);
    }

    Room::new(room_id, owner, member_ids)
        .map_err(|error| HarnessError::Fixture(FixtureError::InvalidFixture(error.to_string())))?;
    Ok(())
}

fn take_next_sse_block(buffer: &mut String) -> Option<String> {
    let lf = buffer.find("\n\n").map(|pos| (pos, 2));
    let crlf = buffer.find("\r\n\r\n").map(|pos| (pos, 4));
    let (pos, len) = match (lf, crlf) {
        (Some(left), Some(right)) => {
            if left.0 <= right.0 {
                left
            } else {
                right
            }
        }
        (Some(found), None) | (None, Some(found)) => found,
        (None, None) => return None,
    };
    let block = buffer[..pos].to_owned();
    buffer.drain(..pos + len);
    Some(block)
}

/// Parses and strictly validates one blank-line-delimited SSE frame block
/// against `contracts/events.yaml` framing, field-order, id, and payload schemas.
pub fn parse_sse_frame(block: &str) -> Result<Option<ParsedSseFrame>, HarnessError> {
    #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
    enum FieldStage {
        Start,
        Id,
        Event,
        Data,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct HeartbeatPayload {
        at: String,
        room_id: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ResetPayload {
        required: bool,
        reason: String,
        snapshot_url: String,
    }

    let mut stage = FieldStage::Start;
    let mut id: Option<i64> = None;
    let mut event: Option<String> = None;
    let mut data_line: Option<&str> = None;

    for raw_line in block.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            return Err(HarnessError::Sse(
                "SSE frame block contains an unexpected embedded blank line".to_owned(),
            ));
        }
        if line.starts_with(':') {
            continue;
        }
        let Some((field, raw_value)) = line.split_once(':') else {
            return Err(HarnessError::Sse(format!(
                "malformed SSE line without colon: {line:?}"
            )));
        };
        let value = raw_value.strip_prefix(' ').unwrap_or(raw_value);
        match field {
            "id" => {
                if stage != FieldStage::Start {
                    return Err(HarnessError::Sse(
                        "SSE id field must appear first and at most once".to_owned(),
                    ));
                }
                if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
                    return Err(HarnessError::Sse(format!(
                        "SSE id must be non-empty ASCII decimal digits: {value:?}"
                    )));
                }
                let parsed = value.parse::<i64>().map_err(|error| {
                    HarnessError::Sse(format!("invalid SSE id {value:?}: {error}"))
                })?;
                if parsed < 1 {
                    return Err(HarnessError::Sse(format!(
                        "SSE id must represent room_seq >= 1, got {parsed}"
                    )));
                }
                id = Some(parsed);
                stage = FieldStage::Id;
            }
            "event" => {
                if stage >= FieldStage::Event {
                    return Err(HarnessError::Sse(
                        "SSE event field must appear once before data".to_owned(),
                    ));
                }
                if value.is_empty() || value.chars().any(char::is_whitespace) {
                    return Err(HarnessError::Sse(format!(
                        "SSE event name must be non-empty without whitespace: {value:?}"
                    )));
                }
                event = Some(value.to_owned());
                stage = FieldStage::Event;
            }
            "data" => {
                if stage != FieldStage::Event {
                    return Err(HarnessError::Sse(
                        "SSE data field must appear exactly once after event".to_owned(),
                    ));
                }
                data_line = Some(value);
                stage = FieldStage::Data;
            }
            other => {
                return Err(HarnessError::Sse(format!(
                    "unexpected SSE field {other:?} outside [id, event, data]"
                )));
            }
        }
    }

    if stage == FieldStage::Start {
        return Ok(None);
    }
    let event = event
        .ok_or_else(|| HarnessError::Sse(format!("SSE frame missing event name: {block:?}")))?;
    let data_text = data_line
        .ok_or_else(|| HarnessError::Sse(format!("SSE frame missing data field: {block:?}")))?;
    let data: Value = serde_json::from_str(data_text).map_err(|error| {
        HarnessError::Sse(format!(
            "SSE frame data is not valid JSON ({data_text:?}): {error}"
        ))
    })?;
    if !data.is_object() {
        return Err(HarnessError::Sse(
            "SSE frame data must be a JSON object".to_owned(),
        ));
    }

    match event.as_str() {
        "heartbeat" => {
            if id.is_some() {
                return Err(HarnessError::Sse(
                    "SSE control frame \"heartbeat\" must not include an id field".to_owned(),
                ));
            }
            let payload: HeartbeatPayload =
                serde_json::from_value(data.clone()).map_err(|err| {
                    HarnessError::Sse(format!(
                        "SSE heartbeat payload does not match contracts/events.yaml: {err}"
                    ))
                })?;
            validate_canonical_utc_timestamp(&payload.at)
                .map_err(|err| HarnessError::Sse(format!("invalid heartbeat.at: {err}")))?;
            if !is_contract_identifier(&payload.room_id) {
                return Err(HarnessError::Sse(format!(
                    "invalid heartbeat.room_id {:?}",
                    payload.room_id
                )));
            }
        }
        "reset" => {
            if id.is_some() {
                return Err(HarnessError::Sse(
                    "SSE control frame \"reset\" must not include an id field".to_owned(),
                ));
            }
            let payload: ResetPayload = serde_json::from_value(data.clone()).map_err(|err| {
                HarnessError::Sse(format!(
                    "SSE reset payload does not match contracts/events.yaml: {err}"
                ))
            })?;
            if !payload.required {
                return Err(HarnessError::Sse(
                    "SSE reset payload must set required=true".to_owned(),
                ));
            }
            if !matches!(
                payload.reason.as_str(),
                "replay_expired" | "sequence_gap" | "authorization_changed" | "queue_overflow"
            ) {
                return Err(HarnessError::Sse(format!(
                    "invalid SSE reset reason {:?}",
                    payload.reason
                )));
            }
            let valid_snapshot_url = payload
                .snapshot_url
                .strip_prefix("/api/v1/rooms/")
                .and_then(|rest| rest.strip_suffix("/snapshot"))
                .is_some_and(is_contract_identifier);
            if !valid_snapshot_url {
                return Err(HarnessError::Sse(format!(
                    "invalid SSE reset snapshot_url {:?}",
                    payload.snapshot_url
                )));
            }
        }
        _ => {
            if !is_contract_event_type(&event) {
                return Err(HarnessError::Sse(format!(
                    "invalid durable SSE event name {event:?}"
                )));
            }
            let Some(frame_id) = id else {
                return Err(HarnessError::Sse(format!(
                    "SSE durable event frame {event:?} must include an id field"
                )));
            };
            if data["room_seq"].as_i64() != Some(frame_id) {
                return Err(HarnessError::Sse(format!(
                    "SSE frame id {frame_id} does not match envelope room_seq {:?}",
                    data["room_seq"]
                )));
            }
            if data["event_type"].as_str() != Some(event.as_str()) {
                return Err(HarnessError::Sse(format!(
                    "SSE event name {event:?} does not match envelope event_type {:?}",
                    data["event_type"]
                )));
            }
        }
    }

    Ok(Some(ParsedSseFrame { id, event, data }))
}

fn is_contract_identifier(value: &str) -> bool {
    let Some((prefix, suffix)) = value.split_once('_') else {
        return false;
    };
    let valid_prefix = prefix
        .bytes()
        .next()
        .is_some_and(|byte| byte.is_ascii_lowercase())
        && prefix
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit());
    let valid_suffix = suffix
        .bytes()
        .next()
        .is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        && suffix.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'.' | b'-')
        });
    valid_prefix && valid_suffix
}

fn is_contract_event_type(value: &str) -> bool {
    let mut segments = value.split('.');
    let Some(first) = segments.next() else {
        return false;
    };
    let valid_first = first
        .bytes()
        .next()
        .is_some_and(|byte| byte.is_ascii_lowercase())
        && first
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit());
    if !valid_first {
        return false;
    }
    let mut rest_count = 0usize;
    for segment in segments {
        if segment.is_empty()
            || !segment
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        {
            return false;
        }
        rest_count += 1;
    }
    rest_count >= 1
}

fn assert_disjoint_from_env_home(temp_home: &Path) -> Result<(), HarnessError> {
    let canonical_temp = fs::canonicalize(temp_home)?;
    let default_home = env_home();
    let comparable_default = fs::canonicalize(&default_home).unwrap_or_else(|_| {
        if let (Some(parent), Some(name)) = (default_home.parent(), default_home.file_name()) {
            if let Ok(canon_parent) = fs::canonicalize(parent) {
                return canon_parent.join(name);
            }
        }
        default_home.clone()
    });
    if canonical_temp == comparable_default
        || canonical_temp.starts_with(&comparable_default)
        || comparable_default.starts_with(&canonical_temp)
    {
        return Err(HarnessError::Isolation(
            "isolated demo home overlaps TERMINALQ_HOME / ~/.terminalq-standalone".to_owned(),
        ));
    }
    Ok(())
}

fn create_unique_private_temp_dir() -> Result<PathBuf, HarnessError> {
    let base = std::env::temp_dir();
    let pid = std::process::id();
    for _ in 0..64 {
        let mut bytes = [0_u8; 16];
        getrandom::getrandom(&mut bytes).map_err(|error| {
            HarnessError::Isolation(format!("failed to generate temp directory nonce: {error}"))
        })?;
        let mut hex = String::with_capacity(bytes.len() * 2);
        const DIGITS: &[u8; 16] = b"0123456789abcdef";
        for byte in bytes {
            hex.push(char::from(DIGITS[usize::from(byte >> 4)]));
            hex.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
        }
        let candidate = base.join(format!("terminalq-qual-{pid}-{hex}"));
        let created = {
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                let mut builder = fs::DirBuilder::new();
                builder.mode(0o700);
                builder.create(&candidate)
            }
            #[cfg(not(unix))]
            {
                fs::create_dir(&candidate)
            }
        };
        match created {
            Ok(()) => return Ok(candidate),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(HarnessError::Io(error)),
        }
    }
    Err(HarnessError::Isolation(
        "could not allocate a unique temporary qualification directory".to_owned(),
    ))
}

fn create_private_dir(path: &Path) -> Result<(), HarnessError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder.create(path)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(path)?;
    }
    Ok(())
}

fn write_private_file(path: &Path, contents: &str) -> Result<(), HarnessError> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(contents.as_bytes())?;
    file.flush()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bootstrap_cookie_validation_enforces_exact_attributes_without_leaking_credential() {
        let credential = "deadbeef0123456789abcdef0123456789abcdef0123456789abcdef01234567";
        let valid = format!("tq_session={credential}; HttpOnly; SameSite=Strict; Path=/api/v1");
        let parsed = validate_bootstrap_set_cookie(&valid, r#"{"session_id":"ses_1234"}"#)
            .expect("valid cookie passes");
        assert_eq!(parsed, format!("tq_session={credential}"));

        // Overbroad Path prefix and missing attributes must fail WITHOUT leaking credential.
        for bad_cookie in [
            format!("tq_session={credential}; HttpOnly; SameSite=Strict; Path=/api/v10"),
            format!("tq_session={credential}; HttpOnly; SameSite=Strict; Path=/api/v1/extra"),
            format!("tq_session={credential}; SameSite=Strict; Path=/api/v1"),
            format!("tq_session={credential}; HttpOnly; Path=/api/v1"),
            "tq_session=; HttpOnly; SameSite=Strict; Path=/api/v1".to_owned(),
            "other_cookie=abc; HttpOnly; SameSite=Strict; Path=/api/v1".to_owned(),
        ] {
            let err = validate_bootstrap_set_cookie(&bad_cookie, "{}")
                .expect_err("malformed cookie must be rejected");
            assert!(
                !err.to_string().contains(credential),
                "cookie validation error leaked raw credential: {err}"
            );
        }

        // Empty credential must never falsely match via substring "".
        let empty_err = validate_bootstrap_set_cookie(
            "tq_session=; HttpOnly; SameSite=Strict; Path=/api/v1",
            "{}",
        )
        .expect_err("empty credential must fail");
        assert!(matches!(empty_err, HarnessError::Http(_)));

        // Credential leaked inside response JSON body must fail with Isolation error.
        let leak_err =
            validate_bootstrap_set_cookie(&valid, &format!(r#"{{"leaked":"{credential}"}}"#))
                .expect_err("leaked credential in session JSON must fail");
        assert!(matches!(leak_err, HarnessError::Isolation(_)));
        assert!(!leak_err.to_string().contains(credential));
    }

    #[test]
    fn canonical_session_identity_compares_fractional_rfc3339_timestamps_chronologically() {
        let valid = json!({
            "session_id": "ses_1234",
            "principal": {"principal_id": "prn_owner_human"},
            "mode": "synthetic",
            "issued_at": "2026-01-15T14:30:00Z",
            "expires_at": "2026-01-15T14:30:00.5Z"
        });
        assert!(
            canonical_session_identity(&valid).is_ok(),
            "fractional expires_at later than whole-second issued_at must be accepted"
        );

        let inverted = json!({
            "session_id": "ses_1234",
            "principal": {"principal_id": "prn_owner_human"},
            "mode": "synthetic",
            "issued_at": "2026-01-15T14:30:00.5Z",
            "expires_at": "2026-01-15T14:30:00Z"
        });
        assert!(
            canonical_session_identity(&inverted).is_err(),
            "whole-second expires_at earlier than fractional issued_at must be rejected"
        );
    }
}
