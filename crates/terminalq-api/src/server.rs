//! Local Axum HTTP server for the TerminalQ browser application.

use crate::auth::{AuthState, LOCAL_OWNER_DISPLAY_NAME, LOCAL_OWNER_PRINCIPAL_ID};
use crate::bot_extensions_routes::BotExtensionsRoutesState;
use crate::bot_extensions_store::BotExtensionsStore;
use crate::config::{AppConfig, Mode};
use crate::health::{
    APPLICATION_VERSION, HealthReport, HealthStartupStage, HealthStatus, LiveDependencies,
    current_utc_timestamp, domain_model_version_label,
};
use crate::live_night_wire::LiveNightWireService;
use crate::live_portfolio::LivePortfolioService;
use crate::memory_routes::MemoryRoutesState;
use crate::policy_guard::PolicyGuardState;
use crate::privacy_lifecycle_routes::{
    PrivacyLifecycleRoutesState, compose_memory_lifecycle_router,
    record_service_revocation_on_revoke,
};
use crate::rooms_lifecycle::{RoomPromotionPrivacyHook, RoomsLifecycleState};
use crate::rooms_membership::RoomsMembershipState;
use crate::rooms_messages::RoomsMessagesState;
use crate::rooms_search_pins::RoomsSearchPinsState;
use crate::rooms_state::RoomsStateRouterState;
use crate::rooms_turns::RoomsTurnsState;
use crate::routes::DEFAULT_JSON_BODY_LIMIT_BYTES;
use crate::runtime_approval_routes::RuntimeApprovalRoutesState;
use crate::runtime_routes::{
    RuntimeCancellationHook, RuntimeCancellationRegistry, RuntimeRoutesState,
};
use crate::runtime_wiring::{
    BackgroundRuntimeSupervisor, LifecycleMaintenanceConfig, MaintenanceTickReport,
    run_startup_recovery,
};
use crate::services_disclosure_routes::ServicesDisclosureState;
use axum::Extension;
use axum::Router;
use axum::extract::{DefaultBodyLimit, Path};
use axum::http::StatusCode;
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, X_CONTENT_TYPE_OPTIONS};
use axum::middleware;
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::policy::PolicyMode;
use terminalq_runtime::revocation_bus::RevocationBus;
use terminalq_runtime::scheduler::{
    CoordinatorSynthesisPolicy, ScheduledBotExecutor, SchedulerConfig, TurnScheduler,
};
use terminalq_runtime::submission::{
    NightWireSubmissionService, ProgressSchedule, SyntheticSubmissionStore,
};
use terminalq_store::STORE_SCHEMA_VERSION;
use terminalq_store::deletion_journal::{PrivacyJournal, default_journal_path_for_store};
use terminalq_store::disclosures::DisclosureStore;
use terminalq_store::dispatch::{
    DEFAULT_DISPATCH_RETRY_INTERVAL, EventDispatchHandle, EventDispatcher, EventDispatcherTelemetry,
};
use terminalq_store::events::EventStore;
use terminalq_store::membership::MembershipStore;
use terminalq_store::memory_store::MemoryStore;
use terminalq_store::messages::MessageStore;
use terminalq_store::room_lifecycle::RoomLifecycleStore;
use terminalq_store::run_recovery::RestartRecoveryReport;
use terminalq_store::search_pins::SearchPinsStore;
use terminalq_store::service_bindings::ServiceBindingStore;
use terminalq_store::tx::AtomicMutationStore;
use terminalq_store::user_room_state::UserRoomStateStore;
use tokio::net::TcpListener;
use tokio::sync::Notify;

const WEB_INDEX_HTML: &str = include_str!("../assets/web/index.html");
// Deliver notices with the code without adding routes to the static asset allowlist.
const WEB_APP_JAVASCRIPT: &str = concat!(
    include_str!("../assets/web/assets/app.js"),
    "\n/*!\nTerminalQ — Apache License 2.0\n",
    include_str!("../../../LICENSE"),
    "\n",
    include_str!("../assets/web/THIRD_PARTY_NOTICES.txt"),
    "\n",
    include_str!("../assets/web/fonts/OFL.txt"),
    "\n*/\n",
);
const WEB_APP_STYLESHEET: &str = include_str!("../assets/web/assets/index.css");

const FONT_LATO_400_LATIN: &[u8] = include_bytes!("../assets/web/fonts/lato-400-latin.woff2");
const FONT_LATO_700_LATIN: &[u8] = include_bytes!("../assets/web/fonts/lato-700-latin.woff2");
const FONT_ARCHIVO_LATIN: &[u8] = include_bytes!("../assets/web/fonts/archivo-latin.woff2");
const FONT_AZERET_MONO_LATIN: &[u8] = include_bytes!("../assets/web/fonts/azeret-mono-latin.woff2");
const FONT_SPECTRAL_400_LATIN: &[u8] =
    include_bytes!("../assets/web/fonts/spectral-400-latin.woff2");
const FONT_SPECTRAL_500_LATIN: &[u8] =
    include_bytes!("../assets/web/fonts/spectral-500-latin.woff2");
const FONT_SPECTRAL_600_LATIN: &[u8] =
    include_bytes!("../assets/web/fonts/spectral-600-latin.woff2");
const FONT_SPECTRAL_400_ITALIC_LATIN: &[u8] =
    include_bytes!("../assets/web/fonts/spectral-400-italic-latin.woff2");
const FONT_SPECTRAL_500_ITALIC_LATIN: &[u8] =
    include_bytes!("../assets/web/fonts/spectral-500-italic-latin.woff2");
const FONT_SPECTRAL_600_ITALIC_LATIN: &[u8] =
    include_bytes!("../assets/web/fonts/spectral-600-italic-latin.woff2");

const BOOTSTRAP_RELAY_SCRIPT: &str = r#"<script>
(() => {
  const opener = window.opener;
  if (!opener) return;
  window.addEventListener("message", async event => {
    if (event.source !== opener || event.origin !== "null" || event.data?.type !== "terminalq-bootstrap") return;
    const secret = event.data.secret;
    if (typeof secret !== "string" || !/^[0-9a-f]{64}$/.test(secret)) return;
    event.data.secret = "";
    const response = await fetch("/api/v1/session/bootstrap", {
      method: "POST",
      headers: {"Content-Type": "application/json"},
      body: JSON.stringify({secret}),
      credentials: "same-origin"
    });
    if (response.ok) {
      opener.postMessage({type: "terminalq-bootstrap-complete"}, "*");
      location.reload();
    }
  });
  opener.postMessage({type: "terminalq-bootstrap-ready"}, "*");
})();
</script>"#;

const REMOTE_BOOTSTRAP_SCRIPT: &str = r#"<script>
(() => {
  const SECRET_RE = /^[0-9a-f]{64}$/;
  const cleanUrl = () => `${location.pathname}${location.search}`;
  const exchange = async (secret) => {
    const response = await fetch("/api/v1/session/bootstrap", {
      method: "POST",
      headers: {"Content-Type": "application/json"},
      body: JSON.stringify({secret}),
      credentials: "same-origin"
    });
    return response.ok;
  };
  const mountPanel = (initialMessage) => {
    if (document.getElementById("terminalq-remote-bootstrap")) return;
    const overlay = document.createElement("div");
    overlay.id = "terminalq-remote-bootstrap";
    overlay.setAttribute("role", "dialog");
    overlay.setAttribute("aria-modal", "true");
    overlay.setAttribute("aria-labelledby", "terminalq-remote-bootstrap-title");
    overlay.style.cssText = "position:fixed;inset:0;z-index:9999;display:flex;align-items:center;justify-content:center;padding:24px;background:rgba(14,12,9,0.92);font-family:inherit;color:#efe9dc;";
    const card = document.createElement("form");
    card.style.cssText = "width:100%;max-width:440px;padding:28px;border:1px solid #3c3428;border-radius:10px;background:#17130e;box-shadow:0 24px 64px rgba(0,0,0,0.55);display:grid;gap:14px;";
    const eyebrow = document.createElement("span");
    eyebrow.textContent = "ONE-TIME SESSION SIGN-IN";
    eyebrow.style.cssText = "font-size:11px;letter-spacing:0.14em;color:#d8a35d;";
    const title = document.createElement("h2");
    title.id = "terminalq-remote-bootstrap-title";
    title.textContent = "Unlock TerminalQ session";
    title.style.cssText = "margin:0;font-size:20px;font-weight:600;color:#f5efe2;";
    const copy = document.createElement("p");
    copy.textContent = "Paste the 64-character one-time bootstrap code from the private handoff file written by tq start.";
    copy.style.cssText = "margin:0;font-size:14px;line-height:1.55;color:#bfb5a3;";
    const input = document.createElement("input");
    input.type = "password";
    input.autocomplete = "one-time-code";
    input.placeholder = "64-character hex bootstrap code";
    input.setAttribute("aria-label", "One-time bootstrap code");
    input.style.cssText = "width:100%;box-sizing:border-box;padding:10px 12px;border:1px solid #4c4233;border-radius:6px;background:#0e0c09;color:#f5efe2;font-family:monospace;font-size:13px;";
    const button = document.createElement("button");
    button.type = "submit";
    button.textContent = "Sign in";
    button.style.cssText = "padding:10px 16px;border:1px solid #d8a35d;border-radius:6px;background:#d8a35d;color:#14100b;font-weight:600;font-size:14px;cursor:pointer;";
    const status = document.createElement("p");
    status.setAttribute("role", "alert");
    status.style.cssText = "margin:0;min-height:1.25em;font-size:13px;color:#f08a6c;";
    if (initialMessage) status.textContent = initialMessage;
    card.addEventListener("submit", async (event) => {
      event.preventDefault();
      const secret = input.value.trim();
      input.value = "";
      if (!SECRET_RE.test(secret)) {
        status.textContent = "Enter the 64-character hexadecimal one-time code from tq start.";
        return;
      }
      button.disabled = true;
      status.textContent = "";
      try {
        if (await exchange(secret)) {
          location.replace(cleanUrl());
          return;
        }
        status.textContent = "One-time sign-in code expired or was already used.";
      } catch {
        status.textContent = "Could not reach the session endpoint. Retry in a moment.";
      } finally {
        button.disabled = false;
      }
    });
    card.append(eyebrow, title, copy, input, button, status);
    overlay.appendChild(card);
    document.body.appendChild(overlay);
  };
  const run = async () => {
    try {
      const response = await fetch("/api/v1/session", {credentials: "same-origin"});
      if (response.status === 401) mountPanel("");
    } catch {}
  };
  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", run, {once: true});
  } else {
    run();
  }
})();
</script>"#;

/// Error returned when the local listener cannot start or serve.
#[derive(Debug)]
pub enum ServerError {
    Bind { port: u16, message: String },
    Store { message: String },
    Serve { message: String },
}

impl std::fmt::Display for ServerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ServerError::Bind { port, message } => {
                write!(f, "cannot bind 127.0.0.1:{port}: {message}")
            }
            ServerError::Store { message } => {
                write!(f, "cannot initialize local store: {message}")
            }
            ServerError::Serve { message } => write!(f, "local server failed: {message}"),
        }
    }
}

impl std::error::Error for ServerError {}

/// Store-validated services that retain exclusive ownership without starting
/// background dispatch. Production startup must bind its listener before
/// consuming this value.
pub struct PreparedServerServices {
    mode: Mode,
    sse: crate::sse::SseService,
    pool: sqlx::SqlitePool,
    mutations: AtomicMutationStore,
    preferences: terminalq_store::preferences::PreferenceStore,
    ownership: Arc<terminalq_store::startup::LocalStoreOwnership>,
    runtime_cancellation: RuntimeCancellationRegistry,
    revocation_bus: Arc<RevocationBus>,
    privacy_journal: Option<PrivacyJournal>,
    recovery_report: Arc<RestartRecoveryReport>,
    custom_executor: Option<Arc<dyn ScheduledBotExecutor>>,
    scheduler_config: SchedulerConfig,
    maintenance_config: LifecycleMaintenanceConfig,
    auto_scheduler_enabled: bool,
    local_anvil_endpoint_url: Option<String>,
    local_anvil_model_id: Option<String>,
    bot_extensions: BotExtensionsStore,
}

impl std::fmt::Debug for PreparedServerServices {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedServerServices")
            .field("mode", &self.mode)
            .field("sse", &self.sse)
            .field("mutations", &self.mutations)
            .field("preferences", &self.preferences)
            .field("ownership", &self.ownership)
            .field("runtime_cancellation", &self.runtime_cancellation)
            .field("has_privacy_journal", &self.privacy_journal.is_some())
            .field("has_custom_executor", &self.custom_executor.is_some())
            .field("auto_scheduler_enabled", &self.auto_scheduler_enabled)
            .finish()
    }
}

impl PreparedServerServices {
    /// Read handle used by startup integration tests and pre-bind wiring.
    pub const fn sse(&self) -> &crate::sse::SseService {
        &self.sse
    }

    /// Non-publishing mutation handle. Commits remain in the durable outbox
    /// until dispatch is started after a successful listener bind.
    pub const fn mutations(&self) -> &AtomicMutationStore {
        &self.mutations
    }

    /// Registry tracking in-flight harness handles and isolated tool workers.
    pub const fn runtime_cancellation_registry(&self) -> &RuntimeCancellationRegistry {
        &self.runtime_cancellation
    }

    /// Shared revocation bus enforcing `<= 1s` revocation propagation across
    /// privacy, service and memory routes.
    pub fn revocation_bus(&self) -> &Arc<RevocationBus> {
        &self.revocation_bus
    }

    /// Independent content-free deletion & revocation journal (`privacy-journal.sqlite3`).
    pub fn privacy_journal(&self) -> Option<&PrivacyJournal> {
        self.privacy_journal.as_ref()
    }

    /// Report captured from startup restart recovery (`RunRecoveryStore::recover_on_restart`).
    pub fn recovery_report(&self) -> &RestartRecoveryReport {
        self.recovery_report.as_ref()
    }

    /// Overrides the [`ScheduledBotExecutor`] wired into the server's
    /// `TurnScheduler` (used by runtime wiring and timeout cancellation tests).
    pub fn with_runtime_executor(mut self, executor: Arc<dyn ScheduledBotExecutor>) -> Self {
        self.custom_executor = Some(executor);
        self
    }

    /// Overrides [`SchedulerConfig`] (e.g. `wall_timeout_override`) for the
    /// server's supervised `TurnScheduler`.
    pub fn with_scheduler_config(mut self, config: SchedulerConfig) -> Self {
        self.scheduler_config = config;
        self
    }

    /// Overrides bounded background lifecycle maintenance cadence, batch caps,
    /// and idempotency retention TTL.
    pub fn with_maintenance_config(mut self, config: LifecycleMaintenanceConfig) -> Self {
        self.maintenance_config = config;
        self
    }

    /// Controls whether the background `TurnScheduler` worker loop starts
    /// automatically. Production defaults to `true`; tests that drive
    /// `TurnStore::start_run` manually may disable automatic draining.
    pub const fn with_auto_scheduler_enabled(mut self, enabled: bool) -> Self {
        self.auto_scheduler_enabled = enabled;
        self
    }

    /// Configures an explicit loopback local Anvil endpoint URL for `Mode::Live`.
    pub fn with_local_anvil_endpoint_url(mut self, url: impl Into<String>) -> Self {
        self.local_anvil_endpoint_url = Some(url.into());
        self
    }

    /// Configures an explicit live local model identifier from `home/live/config.toml`.
    pub fn with_local_anvil_model_id(mut self, model_id: impl Into<String>) -> Self {
        let trimmed = model_id.into();
        let trimmed = trimmed.trim();
        if !trimmed.is_empty() {
            self.local_anvil_model_id = Some(trimmed.to_owned());
        }
        self
    }

    /// Propagates explicitly opted-in live endpoint configuration from
    /// [`LiveDependencies`] into the live runtime adapter before starting
    /// background dispatch (`F1`).
    pub fn with_live_dependencies(mut self, live: &LiveDependencies) -> Self {
        if matches!(self.mode, Mode::Live) && live.opt_in {
            if let Some(endpoint) = live.endpoint.as_deref().map(str::trim) {
                if !endpoint.is_empty() {
                    self.local_anvil_endpoint_url = Some(endpoint.to_owned());
                }
            }
        }
        self
    }

    /// Reusable runtime cancellation hook wired into `terminalq-02-rooms`'s
    /// `POST /api/v1/rooms/{room_id}/runs/{run_id}/cancel` route.
    pub fn runtime_cancellation_hook(&self) -> RuntimeCancellationHook {
        RuntimeCancellationHook::new(Some(self.pool.clone()), self.runtime_cancellation.clone())
    }

    /// Starts the durable event dispatcher, supervised `TurnScheduler` runtime
    /// worker, and bounded background lifecycle maintenance sweeps after the
    /// listener is bound.
    pub fn start_dispatcher(self) -> ServerServices {
        let dispatcher = Arc::new(EventDispatcher::start(
            self.pool.clone(),
            Arc::new(self.sse.clone()),
            DEFAULT_DISPATCH_RETRY_INTERVAL,
        ));
        let policy_mode = match self.mode {
            Mode::Synthetic => PolicyMode::Synthetic,
            Mode::Live => PolicyMode::Live,
        };
        let heartbeat_endpoint_for_routes = self.local_anvil_endpoint_url.clone();
        let runtime_supervisor = Arc::new(
            BackgroundRuntimeSupervisor::start_with_model_and_extensions(
                self.pool.clone(),
                self.mode,
                policy_mode,
                Arc::clone(&self.revocation_bus),
                self.runtime_cancellation.clone(),
                dispatcher.handle(),
                self.privacy_journal.clone(),
                self.custom_executor,
                self.scheduler_config,
                self.maintenance_config,
                self.auto_scheduler_enabled,
                self.local_anvil_endpoint_url,
                self.local_anvil_model_id,
                Some(self.bot_extensions.clone()),
            ),
        );
        let mutations = AtomicMutationStore::with_dispatcher(self.pool, dispatcher.handle());
        ServerServices {
            sse: self.sse,
            mutations,
            preferences: self.preferences,
            dispatcher,
            ownership: self.ownership,
            progress_schedule: None,
            runtime_cancellation: self.runtime_cancellation,
            promotion_privacy_hook: None,
            revocation_bus: self.revocation_bus,
            privacy_journal: self.privacy_journal,
            recovery_report: self.recovery_report,
            runtime_supervisor,
            bot_extensions: self.bot_extensions,
            local_anvil_endpoint_url: heartbeat_endpoint_for_routes,
        }
    }
}

/// Fully initialized production services retained for the server lifetime.
#[derive(Clone)]
pub struct ServerServices {
    sse: crate::sse::SseService,
    mutations: AtomicMutationStore,
    preferences: terminalq_store::preferences::PreferenceStore,
    dispatcher: Arc<EventDispatcher>,
    ownership: Arc<terminalq_store::startup::LocalStoreOwnership>,
    progress_schedule: Option<ProgressSchedule>,
    runtime_cancellation: RuntimeCancellationRegistry,
    promotion_privacy_hook: Option<Arc<dyn RoomPromotionPrivacyHook>>,
    revocation_bus: Arc<RevocationBus>,
    privacy_journal: Option<PrivacyJournal>,
    recovery_report: Arc<RestartRecoveryReport>,
    runtime_supervisor: Arc<BackgroundRuntimeSupervisor>,
    bot_extensions: BotExtensionsStore,
    local_anvil_endpoint_url: Option<String>,
}

impl std::fmt::Debug for ServerServices {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServerServices")
            .field("sse", &self.sse)
            .field("mutations", &self.mutations)
            .field("preferences", &self.preferences)
            .field("dispatcher", &self.dispatcher)
            .field("ownership", &self.ownership)
            .field("progress_schedule", &self.progress_schedule)
            .field("runtime_cancellation", &self.runtime_cancellation)
            .field(
                "has_promotion_privacy_hook",
                &self.promotion_privacy_hook.is_some(),
            )
            .field("has_privacy_journal", &self.privacy_journal.is_some())
            .field("runtime_supervisor", &self.runtime_supervisor)
            .finish()
    }
}

impl ServerServices {
    pub const fn sse(&self) -> &crate::sse::SseService {
        &self.sse
    }

    pub const fn mutations(&self) -> &AtomicMutationStore {
        &self.mutations
    }

    /// Registry tracking in-flight harness handles and isolated tool workers.
    pub const fn runtime_cancellation_registry(&self) -> &RuntimeCancellationRegistry {
        &self.runtime_cancellation
    }

    /// Shared revocation bus enforcing `<= 1s` revocation propagation across
    /// privacy, service and memory routes.
    pub fn revocation_bus(&self) -> &Arc<RevocationBus> {
        &self.revocation_bus
    }

    /// Independent content-free deletion & revocation journal (`privacy-journal.sqlite3`).
    pub fn privacy_journal(&self) -> Option<&PrivacyJournal> {
        self.privacy_journal.as_ref()
    }

    /// Report captured from startup restart recovery (`RunRecoveryStore::recover_on_restart`).
    pub fn recovery_report(&self) -> &RestartRecoveryReport {
        self.recovery_report.as_ref()
    }

    /// Live `TurnScheduler` wired into this server instance.
    pub fn scheduler(&self) -> &TurnScheduler {
        self.runtime_supervisor.scheduler()
    }

    /// Wakes the background `TurnScheduler` worker immediately.
    pub fn wake_scheduler(&self) {
        self.runtime_supervisor.wake_scheduler();
    }

    /// Triggers an immediate bounded lifecycle maintenance sweep
    /// (temporary-room expiry, `PurgeWorker`, and idempotency pruning).
    pub fn trigger_maintenance_sweep(&self) {
        self.runtime_supervisor.trigger_maintenance_sweep();
    }

    /// Returns the most recent bounded lifecycle maintenance tick report, if
    /// any tick has completed.
    pub fn last_maintenance_report(&self) -> Option<MaintenanceTickReport> {
        self.runtime_supervisor.last_maintenance_report()
    }

    /// Returns a sanitized telemetry snapshot from the server's durable
    /// [`EventDispatcher`] (`D002`).
    pub fn dispatcher_telemetry(&self) -> EventDispatcherTelemetry {
        self.dispatcher.telemetry()
    }

    /// Returns `true` when the server's durable [`EventDispatcher`] is in the
    /// degraded state after repeated consecutive outbox failures (`D002`).
    pub fn is_dispatcher_degraded(&self) -> bool {
        self.dispatcher.is_degraded()
    }

    /// Returns `true` once all supervised background runtime and maintenance
    /// tasks have exited cleanly.
    pub fn background_workers_stopped(&self) -> bool {
        self.runtime_supervisor.is_stopped()
    }

    /// Gracefully shuts down the supervised `TurnScheduler` and background
    /// lifecycle maintenance workers, cancelling any active runs cleanly.
    pub async fn shutdown(&self) {
        self.runtime_supervisor.shutdown().await;
    }

    /// Reusable runtime cancellation hook wired into `terminalq-02-rooms`'s
    /// `POST /api/v1/rooms/{room_id}/runs/{run_id}/cancel` route.
    pub fn runtime_cancellation_hook(&self) -> RuntimeCancellationHook {
        RuntimeCancellationHook::new(
            Some(self.preferences.pool().clone()),
            self.runtime_cancellation.clone(),
        )
    }

    /// Overrides the staged submission observation schedule for deterministic
    /// integration tests. Production keeps the default observation window.
    pub fn with_progress_schedule(mut self, schedule: ProgressSchedule) -> Self {
        self.progress_schedule = Some(schedule);
        self
    }

    /// Wires `T405`'s optional [`RoomPromotionPrivacyHook`] into the mounted
    /// [`RoomsLifecycleState`] so `POST /api/v1/rooms/{room_id}/promote`
    /// enforces atomic privacy confirmation without duplicating the route.
    pub fn with_promotion_privacy_hook(mut self, hook: Arc<dyn RoomPromotionPrivacyHook>) -> Self {
        self.promotion_privacy_hook = Some(hook);
        self
    }

    /// Overrides the independent [`PrivacyJournal`] handle for integration tests.
    pub fn with_privacy_journal(mut self, journal: PrivacyJournal) -> Self {
        self.privacy_journal = Some(journal);
        self
    }
}

/// Acquires exclusive store ownership, then opens and validates services
/// without starting the dispatcher. The caller binds first and only then calls
/// `PreparedServerServices::start_dispatcher`.
pub async fn initialize_services(
    config: &AppConfig,
) -> Result<PreparedServerServices, ServerError> {
    let ownership = terminalq_store::startup::acquire_local_ownership(&config.store_path())
        .map_err(|error| ServerError::Store {
            message: error.to_string(),
        })?;
    let pool = terminalq_store::startup::open_local(
        &config.store_path(),
        matches!(config.mode, crate::config::Mode::Synthetic),
    )
    .await
    .map_err(|error| ServerError::Store {
        message: error.to_string(),
    })?;
    let preferences = terminalq_store::preferences::PreferenceStore::new(pool);
    initialize_services_with_ownership_and_preferences(config, Arc::new(ownership), preferences)
        .await
}

/// Acquires exclusive store ownership and validates services over an already
/// coordinated store handle without opening a second SQLite pool.
pub async fn initialize_services_with_preferences(
    config: &AppConfig,
    preferences: terminalq_store::preferences::PreferenceStore,
) -> Result<PreparedServerServices, ServerError> {
    let ownership = terminalq_store::startup::acquire_local_ownership(&config.store_path())
        .map_err(|error| ServerError::Store {
            message: error.to_string(),
        })?;
    initialize_services_with_ownership_and_preferences(config, Arc::new(ownership), preferences)
        .await
}

/// Validates services over an already acquired exclusive ownership guard and
/// coordinated store handle without opening a second SQLite pool.
pub async fn initialize_services_with_ownership_and_preferences(
    config: &AppConfig,
    ownership: Arc<terminalq_store::startup::LocalStoreOwnership>,
    preferences: terminalq_store::preferences::PreferenceStore,
) -> Result<PreparedServerServices, ServerError> {
    let pool = preferences.pool().clone();
    let mutations = AtomicMutationStore::new(pool.clone());
    mutations
        .initialize()
        .await
        .map_err(|error| ServerError::Store {
            message: error.to_string(),
        })?;
    preferences
        .initialize()
        .await
        .map_err(|error| ServerError::Store {
            message: error.to_string(),
        })?;
    terminalq_store::startup::ensure_managed_store_ready(
        &pool,
        matches!(config.mode, crate::config::Mode::Synthetic),
    )
    .await
    .map_err(|error| ServerError::Store {
        message: error.to_string(),
    })?;
    let owner =
        PrincipalId::parse(LOCAL_OWNER_PRINCIPAL_ID).map_err(|error| ServerError::Store {
            message: error.to_string(),
        })?;
    preferences
        .provision_owner_principal(
            &owner,
            LOCAL_OWNER_DISPLAY_NAME,
            terminalq_store::startup::SEED_CREATED_AT,
        )
        .await
        .map_err(|error| ServerError::Store {
            message: error.to_string(),
        })?;
    if matches!(config.mode, crate::config::Mode::Synthetic) {
        let live_store = config.live_root.join("store.sqlite3");
        if let Ok(store) = SyntheticSubmissionStore::from_isolated_paths_with_store(
            config.store_path(),
            &live_store,
            mutations.clone(),
        ) {
            let submission = NightWireSubmissionService::new(store);
            submission
                .reconcile_orphaned_progress()
                .await
                .map_err(|error| ServerError::Store {
                    message: format!("cannot reconcile staged synthetic submissions: {error}"),
                })?;
        }
    }
    let startup_recovered_at = current_utc_timestamp();
    let recovery_report = Arc::new(run_startup_recovery(&pool, &startup_recovered_at).await?);
    let journal_path = default_journal_path_for_store(&config.store_path());
    let privacy_journal =
        PrivacyJournal::open(&journal_path)
            .await
            .map_err(|error| ServerError::Store {
                message: format!("cannot initialize privacy deletion journal: {error}"),
            })?;
    let policy_mode = match config.mode {
        crate::config::Mode::Synthetic => PolicyMode::Synthetic,
        crate::config::Mode::Live => PolicyMode::Live,
    };
    let sse = crate::sse::SseService::new(EventStore::new(pool.clone()))
        .with_disclosure_store(DisclosureStore::new(pool.clone(), policy_mode));
    let bot_extensions = match config.store_path().parent() {
        Some(dir) => BotExtensionsStore::open_in_dir(dir)
            .await
            .map_err(|message| ServerError::Store { message })?,
        None => BotExtensionsStore::open_in_memory()
            .await
            .map_err(|message| ServerError::Store { message })?,
    };
    Ok(PreparedServerServices {
        mode: config.mode,
        sse,
        pool,
        mutations,
        preferences,
        ownership,
        runtime_cancellation: RuntimeCancellationRegistry::new(),
        revocation_bus: RevocationBus::new(),
        privacy_journal: Some(privacy_journal),
        recovery_report,
        custom_executor: None,
        scheduler_config: match config.mode {
            crate::config::Mode::Live => SchedulerConfig {
                coordinator_synthesis_policy:
                    CoordinatorSynthesisPolicy::OnlyWhenCoordinatorPlanned,
                ..SchedulerConfig::default()
            },
            crate::config::Mode::Synthetic => SchedulerConfig::default(),
        },
        maintenance_config: LifecycleMaintenanceConfig::default(),
        auto_scheduler_enabled: true,
        local_anvil_endpoint_url: None,
        local_anvil_model_id: None,
        bot_extensions,
    })
}

async fn compute_report(config: AppConfig, live: LiveDependencies) -> HealthReport {
    let mode = config.mode;
    let instance_id = crate::health::instance_identity(&config);
    match tokio::task::spawn_blocking(move || HealthReport::for_config(&config, &live)).await {
        Ok(report) => report,
        Err(_) => HealthReport {
            status: HealthStatus::Degraded,
            mode,
            app_version: APPLICATION_VERSION,
            schema_version: STORE_SCHEMA_VERSION,
            startup_stage: HealthStartupStage::Failed,
            synthetic: matches!(mode, Mode::Synthetic),
            live_configured: false,
            remediation: vec![
                "Readiness report is temporarily unavailable; retry the request.".to_owned(),
            ],
            generated_at: current_utc_timestamp(),
            instance_id,
            domain_model_version: domain_model_version_label(),
            store_configured: false,
            synthetic_isolated: false,
        },
    }
}

fn escape_html(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// Renders the server-injected `#terminalq-runtime-status` element for the HTML shell.
///
/// When the server is healthy and `startup_stage == "ready"`, the element remains in the DOM
/// with `hidden` and `style="display:none"` so it occupies zero layout height (overriding the
/// `#terminalq-runtime-status { display: flex }` stylesheet rule and keeping the top masthead
/// flush at `y = 0`) while preserving `data-mode`, `data-status`, and status metadata.
/// When the server is degraded, unconfigured, or not yet ready, the banner renders visibly
/// with `role="status"` and `aria-live="polite"`.
pub fn render_runtime_status_banner(report: &HealthReport) -> String {
    let mode = report.mode.as_str();
    let status = report.html_status_label();
    let is_ready = matches!(report.status, HealthStatus::Ok)
        && matches!(report.startup_stage, HealthStartupStage::Ready);
    let remediation = report
        .primary_remediation()
        .map(|message| format!("<p>Unconfigured: {}</p>", escape_html(message)))
        .unwrap_or_default();
    let hidden_attrs = if is_ready {
        " hidden style=\"display:none\""
    } else {
        ""
    };
    format!(
        "<div id=\"terminalq-runtime-status\" data-mode=\"{mode}\" data-status=\"{status}\" role=\"status\" aria-live=\"polite\"{hidden_attrs}><p>Mode: {mode}</p><p>Status: {status}</p>{remediation}</div>"
    )
}

async fn web_index(
    config: AppConfig,
    live: LiveDependencies,
    remote_bootstrap_enabled: bool,
    native_accounts: bool,
) -> impl IntoResponse {
    let report = compute_report(config, live).await;
    let runtime_status = render_runtime_status_banner(&report);
    let scripts = if native_accounts {
        String::new()
    } else if remote_bootstrap_enabled {
        format!("{BOOTSTRAP_RELAY_SCRIPT}{REMOTE_BOOTSTRAP_SCRIPT}")
    } else {
        BOOTSTRAP_RELAY_SCRIPT.to_owned()
    };
    let account_flag = if native_accounts {
        " data-auth=\"accounts\""
    } else {
        ""
    };
    let body = WEB_INDEX_HTML
        .replacen(
            "<div id=\"root\"></div>",
            &format!("{runtime_status}<div id=\"root\"{account_flag}></div>"),
            1,
        )
        .replacen("</body>", &format!("{scripts}</body>"), 1);
    (
        [
            (CONTENT_TYPE, "text/html; charset=utf-8"),
            (CACHE_CONTROL, "no-store"),
        ],
        Html(body),
    )
}

async fn web_app_javascript() -> impl IntoResponse {
    (
        [
            (CONTENT_TYPE, "application/javascript; charset=utf-8"),
            (CACHE_CONTROL, "no-store"),
            (X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        WEB_APP_JAVASCRIPT,
    )
}

async fn web_app_stylesheet() -> impl IntoResponse {
    (
        [
            (CONTENT_TYPE, "text/css; charset=utf-8"),
            (CACHE_CONTROL, "no-store"),
            (X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        WEB_APP_STYLESHEET,
    )
}

fn resolve_embedded_font(name: &str) -> Option<&'static [u8]> {
    match name {
        "lato-400-latin.woff2" => Some(FONT_LATO_400_LATIN),
        "lato-700-latin.woff2" => Some(FONT_LATO_700_LATIN),
        "archivo-latin.woff2" => Some(FONT_ARCHIVO_LATIN),
        "azeret-mono-latin.woff2" => Some(FONT_AZERET_MONO_LATIN),
        "spectral-400-latin.woff2" => Some(FONT_SPECTRAL_400_LATIN),
        "spectral-500-latin.woff2" => Some(FONT_SPECTRAL_500_LATIN),
        "spectral-600-latin.woff2" => Some(FONT_SPECTRAL_600_LATIN),
        "spectral-400-italic-latin.woff2" => Some(FONT_SPECTRAL_400_ITALIC_LATIN),
        "spectral-500-italic-latin.woff2" => Some(FONT_SPECTRAL_500_ITALIC_LATIN),
        "spectral-600-italic-latin.woff2" => Some(FONT_SPECTRAL_600_ITALIC_LATIN),
        _ => None,
    }
}

async fn web_font_asset(Path(name): Path<String>) -> Response {
    match resolve_embedded_font(name.as_str()) {
        Some(bytes) => (
            [
                (CONTENT_TYPE, "font/woff2"),
                (CACHE_CONTROL, "no-store"),
                (X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            bytes,
        )
            .into_response(),
        None => (StatusCode::NOT_FOUND, [(CACHE_CONTROL, "no-store")]).into_response(),
    }
}

/// Builds the local router with a fresh fail-closed authentication state.
pub fn router(config: AppConfig, live: LiveDependencies) -> Router {
    let auth = AuthState::disabled(config.mode);
    router_with_auth(config, live, auth)
}

/// Builds the local router with launcher-provided one-time authentication.
pub fn router_with_auth(config: AppConfig, live: LiveDependencies, auth: AuthState) -> Router {
    router_with_optional_services(
        config,
        live,
        auth,
        None,
        None,
        None,
        None,
        None,
        RuntimeCancellationRegistry::new(),
        None,
        None,
        None,
        None,
        None,
    )
}

/// Builds the local router with durable preference and authorized reopen state.
pub fn router_with_auth_and_preferences(
    config: AppConfig,
    live: LiveDependencies,
    auth: AuthState,
    preferences: terminalq_store::preferences::PreferenceStore,
) -> Router {
    router_with_optional_services(
        config,
        live,
        auth,
        Some(preferences),
        None,
        None,
        None,
        None,
        RuntimeCancellationRegistry::new(),
        None,
        None,
        None,
        None,
        None,
    )
}

/// Builds the local router with durable store state and an explicit
/// [`RuntimeCancellationRegistry`] so callers can inspect and invoke the
/// mounted runtime cancellation hook alongside all `/api/v1` runtime routes.
pub fn router_with_auth_and_runtime(
    config: AppConfig,
    live: LiveDependencies,
    auth: AuthState,
    preferences: terminalq_store::preferences::PreferenceStore,
    runtime_cancellation: RuntimeCancellationRegistry,
) -> Router {
    router_with_optional_services(
        config,
        live,
        auth,
        Some(preferences),
        None,
        None,
        None,
        None,
        runtime_cancellation,
        None,
        None,
        None,
        None,
        None,
    )
}

/// Builds the local router with authenticated room-scoped SSE delivery.
pub fn router_with_auth_and_sse(
    config: AppConfig,
    live: LiveDependencies,
    auth: AuthState,
    sse: crate::sse::SseService,
) -> Router {
    router_with_optional_services(
        config,
        live,
        auth,
        None,
        Some(sse),
        None,
        None,
        None,
        RuntimeCancellationRegistry::new(),
        None,
        None,
        None,
        None,
        None,
    )
}

/// Builds the live-mode router with explicit [`LivePortfolioService`] and
/// [`LiveNightWireService`] handles for production wiring and recorded-HTTP
/// live integration tests.
pub fn router_with_auth_and_live(
    config: AppConfig,
    live: LiveDependencies,
    auth: AuthState,
    live_portfolio: LivePortfolioService,
    live_night_wire: Option<LiveNightWireService>,
) -> Router {
    router_with_components(
        config,
        live,
        auth,
        None,
        None,
        None,
        live_portfolio,
        live_night_wire,
        RuntimeCancellationRegistry::new(),
        None,
        None,
        None,
        None,
        None,
        None,
    )
}

/// Builds the production router and retains the publishing mutation store used
/// by future mutation handlers alongside the shared SSE hub and supervised
/// background runtime/maintenance workers.
pub fn router_with_auth_and_services(
    config: AppConfig,
    live: LiveDependencies,
    auth: AuthState,
    services: ServerServices,
) -> Router {
    let ServerServices {
        sse,
        mutations,
        preferences,
        dispatcher,
        ownership,
        progress_schedule,
        runtime_cancellation,
        promotion_privacy_hook,
        revocation_bus,
        privacy_journal,
        recovery_report: _,
        runtime_supervisor,
        bot_extensions,
        local_anvil_endpoint_url,
    } = services;
    let submission_dispatcher = dispatcher.handle();
    let extensions_pool = preferences.pool().clone();
    let voice_config = crate::voice_routes::VoiceConfig::from_env(local_anvil_endpoint_url.clone());
    let voice_router = crate::voice_routes::router(crate::voice_routes::VoiceRoutesState {
        auth: auth.clone(),
        mode: config.mode,
        config: voice_config,
    });
    let extensions_router = crate::bot_extensions_routes::router(BotExtensionsRoutesState {
        auth: auth.clone(),
        mode: config.mode,
        pool: extensions_pool,
        extensions: bot_extensions,
        dispatcher: submission_dispatcher.clone(),
        local_anvil_endpoint_url,
    })
    .merge(voice_router);
    let scheduler_wakeup = runtime_supervisor.scheduler_wakeup();
    router_with_optional_services(
        config,
        live,
        auth,
        Some(preferences),
        Some(sse),
        Some(mutations.clone()),
        Some(submission_dispatcher),
        progress_schedule,
        runtime_cancellation,
        promotion_privacy_hook,
        Some(revocation_bus),
        privacy_journal,
        Some(scheduler_wakeup),
        Some(extensions_router),
    )
    .layer(Extension(mutations))
    .layer(Extension(dispatcher))
    .layer(Extension(ownership))
    .layer(Extension(runtime_supervisor))
}

#[allow(clippy::too_many_arguments)]
fn router_with_optional_services(
    config: AppConfig,
    live: LiveDependencies,
    auth: AuthState,
    preferences: Option<terminalq_store::preferences::PreferenceStore>,
    sse: Option<crate::sse::SseService>,
    submission_store: Option<AtomicMutationStore>,
    submission_dispatcher: Option<EventDispatchHandle>,
    progress_schedule: Option<ProgressSchedule>,
    runtime_cancellation: RuntimeCancellationRegistry,
    promotion_privacy_hook: Option<Arc<dyn RoomPromotionPrivacyHook>>,
    revocation_bus: Option<Arc<RevocationBus>>,
    privacy_journal: Option<PrivacyJournal>,
    scheduler_wakeup: Option<Arc<Notify>>,
    extensions_router: Option<Router>,
) -> Router {
    let event_dispatcher = submission_dispatcher.clone();
    let submission = match config.mode {
        crate::config::Mode::Synthetic => {
            let store = match (submission_store, submission_dispatcher) {
                (Some(store), _) => SyntheticSubmissionStore::from_isolated_paths_with_store(
                    config.store_path(),
                    config.live_root.join("store.sqlite3"),
                    store,
                ),
                (None, Some(dispatcher)) => {
                    SyntheticSubmissionStore::from_isolated_paths_with_dispatcher(
                        config.store_path(),
                        config.live_root.join("store.sqlite3"),
                        dispatcher,
                    )
                }
                (None, None) => SyntheticSubmissionStore::from_isolated_paths(
                    config.store_path(),
                    config.live_root.join("store.sqlite3"),
                ),
            };
            store.ok().map(|store| match progress_schedule {
                Some(schedule) => {
                    NightWireSubmissionService::with_progress_schedule(store, schedule)
                }
                None => NightWireSubmissionService::new(store),
            })
        }
        crate::config::Mode::Live => None,
    };
    let mut live_portfolio = LivePortfolioService::from_config(&config, live.clone());
    if let Some(ref bus) = revocation_bus {
        live_portfolio = live_portfolio.with_revocation_bus(Arc::clone(bus));
    }
    let live_night_wire = match config.mode {
        crate::config::Mode::Live => {
            let mut nw = LiveNightWireService::from_portfolio(live_portfolio.clone());
            if let Some(ref prefs) = preferences {
                nw = nw.with_durable_store(
                    prefs.pool().clone(),
                    event_dispatcher.clone(),
                    sse.clone(),
                );
            }
            Some(nw)
        }
        crate::config::Mode::Synthetic => None,
    };
    router_with_components(
        config,
        live,
        auth,
        preferences,
        submission,
        sse,
        live_portfolio,
        live_night_wire,
        runtime_cancellation,
        event_dispatcher,
        promotion_privacy_hook,
        revocation_bus,
        privacy_journal,
        scheduler_wakeup,
        extensions_router,
    )
}

#[derive(serde::Serialize)]
struct HealthEnvelope {
    #[serde(flatten)]
    report: HealthReport,
    #[serde(skip_serializing_if = "Option::is_none")]
    live_providers: Option<Vec<terminalq_live::provider_health::ProviderHealthSummary>>,
}

#[derive(serde::Serialize)]
struct ModeStatusEnvelope {
    mode: Mode,
    synthetic: bool,
}

#[allow(clippy::too_many_arguments)]
fn router_with_components(
    config: AppConfig,
    live: LiveDependencies,
    auth: AuthState,
    preferences: Option<terminalq_store::preferences::PreferenceStore>,
    submission: Option<NightWireSubmissionService>,
    sse: Option<crate::sse::SseService>,
    live_portfolio: LivePortfolioService,
    live_night_wire: Option<LiveNightWireService>,
    runtime_cancellation: RuntimeCancellationRegistry,
    event_dispatcher: Option<EventDispatchHandle>,
    promotion_privacy_hook: Option<Arc<dyn RoomPromotionPrivacyHook>>,
    revocation_bus: Option<Arc<RevocationBus>>,
    privacy_journal: Option<PrivacyJournal>,
    scheduler_wakeup: Option<Arc<Notify>>,
    extensions_router: Option<Router>,
) -> Router {
    let policy_mode = match config.mode {
        crate::config::Mode::Synthetic => PolicyMode::Synthetic,
        crate::config::Mode::Live => PolicyMode::Live,
    };
    let allowed_origin = auth.allowed_origin().cloned();
    let remote_bootstrap_enabled = allowed_origin.is_some();
    let native_auth = auth
        .accounts
        .as_ref()
        .map(|accounts| (auth.clone(), accounts.clone()));
    let native_accounts = native_auth.is_some();
    let default_journal_path = default_journal_path_for_store(&config.store_path());
    let index_config = config.clone();
    let index_live = live.clone();
    let index = move || {
        let config = index_config.clone();
        let live = index_live.clone();
        async move { web_index(config, live, remote_bootstrap_enabled, native_accounts).await }
    };

    let health_config = config.clone();
    let health_live = live.clone();
    let health_portfolio = live_portfolio.clone();
    let health = move || {
        let config = health_config.clone();
        let live = health_live.clone();
        let portfolio = health_portfolio.clone();
        async move {
            let report = compute_report(config, live).await;
            let live_providers = portfolio.evaluate_health_live_providers().await;
            let envelope = HealthEnvelope {
                report,
                live_providers,
            };
            match serde_json::to_string(&envelope) {
                Ok(body) => (
                    [
                        (CONTENT_TYPE, "application/json"),
                        (CACHE_CONTROL, "no-store"),
                        (X_CONTENT_TYPE_OPTIONS, "nosniff"),
                    ],
                    body,
                )
                    .into_response(),
                Err(_) => crate::routes::internal_problem("/api/v1/health"),
            }
        }
    };

    let diagnostics_config = config.clone();
    let diagnostics_live = live.clone();
    let diagnostics_portfolio = live_portfolio.clone();
    let diagnostics = move || {
        let config = diagnostics_config.clone();
        let live = diagnostics_live.clone();
        let portfolio = diagnostics_portfolio.clone();
        async move {
            let report = compute_report(config, live).await;
            let live_providers = portfolio.evaluate_health_live_providers().await;
            let envelope = HealthEnvelope {
                report,
                live_providers,
            };
            match serde_json::to_string(&envelope) {
                Ok(body) => (
                    [
                        (CONTENT_TYPE, "application/json"),
                        (CACHE_CONTROL, "no-store"),
                        (X_CONTENT_TYPE_OPTIONS, "nosniff"),
                    ],
                    body,
                )
                    .into_response(),
                Err(_) => crate::routes::internal_problem("/api/v1/diagnostics"),
            }
        }
    };

    let mode_value = config.mode;
    let mode = move || async move {
        let envelope = ModeStatusEnvelope {
            mode: mode_value,
            synthetic: matches!(mode_value, Mode::Synthetic),
        };
        match serde_json::to_string(&envelope) {
            Ok(body) => (
                [
                    (CONTENT_TYPE, "application/json"),
                    (CACHE_CONTROL, "no-store"),
                    (X_CONTENT_TYPE_OPTIONS, "nosniff"),
                ],
                body,
            )
                .into_response(),
            Err(_) => crate::routes::internal_problem("/api/v1/mode"),
        }
    };

    let protected_health_routes = Router::new()
        .route("/api/v1/diagnostics", get(diagnostics))
        .route("/api/v1/mode", get(mode))
        .layer(middleware::from_fn_with_state(
            PolicyGuardState::new(auth.clone(), mode_value),
            crate::policy_guard::enforce_authenticated_policy_guard,
        ));

    let live_room_routes_active = live_night_wire.is_some();
    let submission_snapshot = submission.is_some() || live_room_routes_active;
    let runtime_pool = preferences.as_ref().map(|prefs| prefs.pool().clone());
    let submission_preferences = preferences.clone();
    let protected_routes = if submission_snapshot {
        crate::routes::router_without_snapshot(auth.clone(), preferences)
    } else {
        match preferences {
            Some(preferences) => crate::routes::router_with_preferences(auth.clone(), preferences),
            None => crate::routes::router(auth.clone()),
        }
    };
    let runtime_state = RuntimeRoutesState::with_cancellation(
        auth.clone(),
        runtime_pool.clone(),
        runtime_cancellation,
    );
    let runtime_cancel_hook = runtime_state.cancellation_hook();
    let mut runtime_approval_state =
        RuntimeApprovalRoutesState::new(auth.clone(), runtime_pool.clone());
    if let Some(mounted_sse) = sse.as_ref() {
        runtime_approval_state = runtime_approval_state.with_sse_sink(mounted_sse.clone());
    }
    let mut runtime_approval_router =
        crate::runtime_approval_routes::router(runtime_approval_state);
    if let Some(dispatcher) = event_dispatcher.as_ref() {
        runtime_approval_router = runtime_approval_router
            .layer(middleware::from_fn(wake_event_dispatcher_on_mutation))
            .layer(Extension(dispatcher.clone()));
    }

    let ticker_auth = auth.clone();
    let ticker_pool = runtime_pool.clone();
    let ticker_live_portfolio = live_portfolio.clone();
    let mut app = Router::new()
        .route("/", get(index))
        .route("/assets/app.js", get(web_app_javascript))
        .route("/assets/index.css", get(web_app_stylesheet))
        .route("/fonts/{name}", get(web_font_asset))
        .route("/api/v1/health", get(health))
        .merge(protected_health_routes)
        .merge(protected_routes)
        .merge(crate::live_portfolio::router(auth.clone(), live_portfolio))
        .merge(crate::runtime_routes::router(runtime_state))
        .merge(runtime_approval_router);

    let mut run_cancel_fallback: Option<Router> = None;
    if let Some(pool) = runtime_pool {
        let revocation_bus = revocation_bus.unwrap_or_else(RevocationBus::new);
        let mut services_disclosure_state = ServicesDisclosureState::new(
            auth.clone(),
            ServiceBindingStore::new(pool.clone(), policy_mode),
            DisclosureStore::new(pool.clone(), policy_mode),
            revocation_bus.clone(),
        );
        if let Some(mounted_sse) = sse.as_ref() {
            services_disclosure_state =
                services_disclosure_state.with_sse_sink(mounted_sse.clone());
        }
        let effective_promotion_hook = promotion_privacy_hook
            .unwrap_or_else(|| services_disclosure_state.promotion_privacy_hook());

        let lifecycle_state =
            RoomsLifecycleState::new(auth.clone(), RoomLifecycleStore::new(pool.clone()))
                .with_promotion_privacy_hook(effective_promotion_hook);
        let membership_state = RoomsMembershipState::new(
            auth.clone(),
            MembershipStore::new(pool.clone()).with_shared_human_rooms_enabled(native_accounts),
        );
        let mut messages_state =
            RoomsMessagesState::new(auth.clone(), MessageStore::new(pool.clone()));
        if let Some(wakeup) = scheduler_wakeup.as_ref() {
            messages_state = messages_state.with_scheduler_wakeup(Arc::clone(wakeup));
        }
        let search_pins_state =
            RoomsSearchPinsState::new(auth.clone(), SearchPinsStore::new(pool.clone()));
        let rooms_state =
            RoomsStateRouterState::new(auth.clone(), UserRoomStateStore::new(pool.clone()));
        let mut turns_state = RoomsTurnsState::new(auth.clone(), pool.clone())
            .with_runtime_cancellation_hook(runtime_cancel_hook.clone());
        if let Some(dispatcher) = event_dispatcher.as_ref() {
            turns_state = turns_state.with_dispatcher(dispatcher.clone());
        }
        if let Some(wakeup) = scheduler_wakeup.as_ref() {
            turns_state = turns_state.with_scheduler_wakeup(Arc::clone(wakeup));
        }

        let memory_store = MemoryStore::new(pool, policy_mode);
        let memory_state = MemoryRoutesState::new(auth.clone(), memory_store.clone())
            .with_sse(services_disclosure_state.sse().clone());
        let mut privacy_lifecycle_state =
            PrivacyLifecycleRoutesState::from_memory_store(auth.clone(), memory_store)
                .with_revocation_bus(revocation_bus)
                .with_sse(services_disclosure_state.sse().clone());
        privacy_lifecycle_state = match privacy_journal {
            Some(journal) => privacy_lifecycle_state.with_privacy_journal(journal),
            None => privacy_lifecycle_state.with_privacy_journal_path(default_journal_path),
        };

        let mut room_routers = Router::new()
            .merge(crate::rooms_lifecycle::router_with_state(lifecycle_state))
            .merge(crate::rooms_membership::router_with_state(membership_state))
            .merge(crate::rooms_messages::router_with_state(messages_state))
            .merge(crate::rooms_search_pins::router_with_state(
                search_pins_state,
            ))
            .merge(crate::rooms_state::router_with_state(rooms_state))
            .merge(crate::rooms_turns::router_without_run_cancel(
                turns_state.clone(),
            ));

        // Mount all PRD-4 privacy sub-routers (services/disclosures REST without
        // duplicating `/api/v1/rooms/{room_id}/events`, scoped memories, exports,
        // and tracked deletions) behind the app-wide `policy_guard` with zero route collisions.
        let mut privacy_routers = Router::new()
            .merge(
                crate::services_disclosure_routes::router(services_disclosure_state).layer(
                    middleware::from_fn_with_state(
                        privacy_lifecycle_state.clone(),
                        record_service_revocation_on_revoke,
                    ),
                ),
            )
            .merge(compose_memory_lifecycle_router(
                memory_state,
                privacy_lifecycle_state,
            ));

        let mut cancel_router = crate::rooms_turns::run_cancel_router(turns_state);
        if let Some(ref dispatcher) = event_dispatcher {
            room_routers = room_routers
                .layer(middleware::from_fn(wake_event_dispatcher_on_mutation))
                .layer(Extension(dispatcher.clone()));
            privacy_routers = privacy_routers
                .layer(middleware::from_fn(wake_event_dispatcher_on_mutation))
                .layer(Extension(dispatcher.clone()));
            cancel_router = cancel_router
                .layer(middleware::from_fn(wake_event_dispatcher_on_mutation))
                .layer(Extension(dispatcher.clone()));
        }
        app = app.merge(room_routers).merge(privacy_routers);
        run_cancel_fallback = Some(cancel_router);
    }

    if let Some(live_nw) = live_night_wire {
        if let Some(sse) = sse {
            let sse_portfolio = live_nw.portfolio().clone();
            app = app
                .merge(crate::live_night_wire::router_without_events(
                    auth.clone(),
                    live_nw,
                ))
                .merge(crate::sse::router_with_live_portfolio(
                    auth,
                    sse,
                    sse_portfolio,
                ));
        } else {
            app = app.merge(crate::live_night_wire::router(auth, live_nw));
        }
    } else {
        app = app.merge(crate::submission::router(
            auth.clone(),
            submission,
            submission_preferences,
        ));
        if let Some(sse) = sse {
            app = app.merge(crate::sse::router(auth, sse));
        }
    }
    if let Some(ext_router) = extensions_router {
        app = app.merge(ext_router);
    }
    let compare_router = crate::market_compare::router(
        crate::market_compare::MarketCompareRoutesState::new(ticker_auth.clone(), config.mode),
    );
    let portfolio_positions_router = ticker_pool.clone().map(|pool| {
        crate::portfolio_positions::router(
            crate::portfolio_positions::PortfolioPositionsRoutesState::new(
                ticker_auth.clone(),
                config.mode,
                pool,
            ),
        )
    });
    let chart_snapshot_router = ticker_pool.clone().map(|pool| {
        let mut r =
            crate::chart_snapshot::router(crate::chart_snapshot::ChartSnapshotRoutesState::new(
                ticker_auth.clone(),
                config.mode,
                pool,
            ));
        if let Some(dispatcher) = event_dispatcher.as_ref() {
            r = r
                .layer(middleware::from_fn(wake_event_dispatcher_on_mutation))
                .layer(Extension(dispatcher.clone()));
        }
        r
    });
    let documents_vault_root = config
        .store_path()
        .parent()
        .map(|parent| parent.join("documents"))
        .unwrap_or_else(|| config.active_root().join("documents"));
    let documents_router = ticker_pool.clone().map(|pool| {
        let mut r = crate::documents_api::router(crate::documents_api::DocumentsRoutesState::new(
            ticker_auth.clone(),
            config.mode,
            pool,
            documents_vault_root.clone(),
        ));
        if let Some(dispatcher) = event_dispatcher.as_ref() {
            r = r
                .layer(middleware::from_fn(wake_event_dispatcher_on_mutation))
                .layer(Extension(dispatcher.clone()));
        }
        r
    });
    let byo_catalysts_path = config
        .store_path()
        .parent()
        .map(|parent| parent.join("byo_catalysts.json"))
        .unwrap_or_else(|| config.active_root().join("byo_catalysts.json"));
    let catalysts_router = ticker_pool.clone().map(|pool| {
        crate::catalysts_api::router(
            crate::catalysts_api::CatalystsRoutesState::new(ticker_auth.clone(), config.mode, pool)
                .with_byo_calendar_path(byo_catalysts_path.clone()),
        )
    });
    let catalyst_heartbeat_router = ticker_pool.clone().map(|pool| {
        let mut r = crate::heartbeat_catalysts::router(
            crate::heartbeat_catalysts::CatalystHeartbeatRoutesState::new(
                ticker_auth.clone(),
                config.mode,
                pool,
            ),
        );
        if let Some(dispatcher) = event_dispatcher.as_ref() {
            r = r
                .layer(middleware::from_fn(wake_event_dispatcher_on_mutation))
                .layer(Extension(dispatcher.clone()));
        }
        r
    });
    let research_workflows_router = ticker_pool.clone().map(|pool| {
        let mut r = crate::research_workflows_api::router(
            crate::research_workflows_api::ResearchWorkflowsRoutesState::new(
                ticker_auth.clone(),
                config.mode,
                pool,
            ),
        );
        if let Some(dispatcher) = event_dispatcher.as_ref() {
            r = r
                .layer(middleware::from_fn(wake_event_dispatcher_on_mutation))
                .layer(Extension(dispatcher.clone()));
        }
        r
    });
    let thesis_router = ticker_pool.clone().map(|pool| {
        let mut r = crate::thesis_api::router(crate::thesis_api::ThesisRoutesState::new(
            ticker_auth.clone(),
            config.mode,
            pool,
        ));
        if let Some(dispatcher) = event_dispatcher.as_ref() {
            r = r
                .layer(middleware::from_fn(wake_event_dispatcher_on_mutation))
                .layer(Extension(dispatcher.clone()));
        }
        r
    });
    let compiled_brief_router = ticker_pool.clone().map(|pool| {
        let mut r =
            crate::compiled_brief::router(crate::compiled_brief::CompiledBriefRoutesState::new(
                ticker_auth.clone(),
                config.mode,
                pool,
            ));
        if let Some(dispatcher) = event_dispatcher.as_ref() {
            r = r
                .layer(middleware::from_fn(wake_event_dispatcher_on_mutation))
                .layer(Extension(dispatcher.clone()));
        }
        r
    });
    let ticker_router =
        crate::market_ticker::router(crate::market_ticker::MarketTickerRoutesState {
            auth: ticker_auth,
            mode: config.mode,
            pool: ticker_pool,
            live_portfolio: Some(ticker_live_portfolio),
            cache: Arc::new(crate::market_ticker::MarketTickerCache::new()),
        });
    app = app.merge(ticker_router).merge(compare_router);
    if let Some(positions_router) = portfolio_positions_router {
        app = app.merge(positions_router);
    }
    if let Some(snapshot_router) = chart_snapshot_router {
        app = app.merge(snapshot_router);
    }
    if let Some(docs_router) = documents_router {
        app = app.merge(docs_router);
    }
    if let Some(cat_router) = catalysts_router {
        app = app.merge(cat_router);
    }
    if let Some(hb_router) = catalyst_heartbeat_router {
        app = app.merge(hb_router);
    }
    if let Some(workflows_router) = research_workflows_router {
        app = app.merge(workflows_router);
    }
    if let Some(theses_router) = thesis_router {
        app = app.merge(theses_router);
    }
    if let Some(briefs_router) = compiled_brief_router {
        app = app.merge(briefs_router);
    }
    if let Some(cancel_router) = run_cancel_fallback {
        app = app.fallback_service(cancel_router);
    }
    let intake = native_auth
        .as_ref()
        .and_then(|(_, accounts)| crate::account_routes::public_router(accounts.clone()));
    if let Some((auth, accounts)) = native_auth {
        app = app
            .merge(crate::account_routes::router(auth.clone(), accounts))
            .layer(middleware::from_fn_with_state(
                auth,
                crate::account_routes::authorize,
            ));
    }
    let app = app
        .layer(DefaultBodyLimit::max(DEFAULT_JSON_BODY_LIMIT_BYTES))
        .layer(Extension(runtime_cancel_hook))
        .layer(middleware::from_fn(
            crate::policy_guard::enforce_request_safety,
        ));
    let app = if let Some(allowed_origin) = allowed_origin {
        app.layer(Extension(allowed_origin))
    } else {
        app
    };
    // Only the optional, credential-free intake has its own origin policy.
    // Never apply the public website's origin list to any workspace action.
    match intake {
        Some(route) => app.merge(route),
        None => app,
    }
}

async fn wake_event_dispatcher_on_mutation(
    Extension(dispatcher): Extension<EventDispatchHandle>,
    request: axum::extract::Request,
    next: middleware::Next,
) -> Response {
    let is_mutation = !matches!(
        *request.method(),
        axum::http::Method::GET | axum::http::Method::HEAD
    );
    let response = next.run(request).await;
    if is_mutation && response.status().is_success() {
        dispatcher.wake();
    }
    response
}

/// Binds the local loopback address on an explicit port.
pub async fn bind(port: u16) -> Result<(TcpListener, SocketAddr), ServerError> {
    let addr: SocketAddr = ([127, 0, 0, 1], port).into();
    let listener = TcpListener::bind(addr)
        .await
        .map_err(|error| ServerError::Bind {
            port,
            message: error.to_string(),
        })?;
    let local = listener.local_addr().map_err(|error| ServerError::Bind {
        port,
        message: error.to_string(),
    })?;
    Ok((listener, local))
}

/// Serves the local application on an already-bound listener until shutdown.
pub async fn serve_on(
    listener: TcpListener,
    config: AppConfig,
    live: LiveDependencies,
    preferences: terminalq_store::preferences::PreferenceStore,
) -> Result<(), ServerError> {
    let auth = AuthState::disabled(config.mode);
    serve_on_with_auth(listener, config, live, auth, preferences).await
}

/// Serves with launcher-created authentication and an already coordinated store.
/// The caller owns the maintenance lease for the lifetime of this future.
pub async fn serve_on_with_auth(
    listener: TcpListener,
    config: AppConfig,
    live: LiveDependencies,
    auth: AuthState,
    preferences: terminalq_store::preferences::PreferenceStore,
) -> Result<(), ServerError> {
    let prepared = Box::pin(initialize_services_with_preferences(&config, preferences)).await?;
    let services = prepared.with_live_dependencies(&live).start_dispatcher();
    serve_on_with_auth_and_services(listener, config, live, auth, services).await
}

/// Serves with services that were fully initialized before startup readiness
/// and shuts down supervised background workers cleanly when the server exits.
pub async fn serve_on_with_auth_and_services(
    listener: TcpListener,
    config: AppConfig,
    live: LiveDependencies,
    auth: AuthState,
    services: ServerServices,
) -> Result<(), ServerError> {
    let shutdown_services = services.clone();
    let result = axum::serve(
        listener,
        router_with_auth_and_services(config, live, auth, services),
    )
    .await
    .map_err(|error| ServerError::Serve {
        message: error.to_string(),
    });
    shutdown_services.shutdown().await;
    result
}

/// Serves with services and an explicit graceful-shutdown signal, ensuring the
/// supervised `TurnScheduler` and lifecycle maintenance workers stop cleanly
/// before returning.
pub async fn serve_on_with_auth_and_services_graceful<F>(
    listener: TcpListener,
    config: AppConfig,
    live: LiveDependencies,
    auth: AuthState,
    services: ServerServices,
    shutdown_signal: F,
) -> Result<(), ServerError>
where
    F: Future<Output = ()> + Send + 'static,
{
    let shutdown_services = services.clone();
    let result = axum::serve(
        listener,
        router_with_auth_and_services(config, live, auth, services),
    )
    .with_graceful_shutdown(shutdown_signal)
    .await
    .map_err(|error| ServerError::Serve {
        message: error.to_string(),
    });
    shutdown_services.shutdown().await;
    result
}

/// Serves authenticated REST routes and room-scoped SSE delivery.
pub async fn serve_on_with_auth_and_sse(
    listener: TcpListener,
    config: AppConfig,
    live: LiveDependencies,
    auth: AuthState,
    sse: crate::sse::SseService,
) -> Result<(), ServerError> {
    axum::serve(listener, router_with_auth_and_sse(config, live, auth, sse))
        .await
        .map_err(|error| ServerError::Serve {
            message: error.to_string(),
        })
}
