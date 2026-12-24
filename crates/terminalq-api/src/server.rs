//! Local Axum HTTP server for the TerminalQ browser application.

use crate::auth::{AuthState, LOCAL_OWNER_DISPLAY_NAME, LOCAL_OWNER_PRINCIPAL_ID};
use crate::config::AppConfig;
use crate::health::{APPLICATION_VERSION, HealthReport, HealthStatus, LiveDependencies};
use axum::Router;
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::middleware;
use axum::response::{Html, IntoResponse};
use axum::routing::get;
use chrono::{DateTime, SecondsFormat, Utc};
use std::net::SocketAddr;
use std::time::SystemTime;
use terminalq_domain::DOMAIN_MODEL_VERSION;
use terminalq_domain::identity::PrincipalId;
use terminalq_runtime::submission::{NightWireSubmissionService, SyntheticSubmissionStore};
use terminalq_store::STORE_SCHEMA_VERSION;
use tokio::net::TcpListener;

const WEB_INDEX_HTML: &str = include_str!("../assets/web/index.html");
const WEB_APP_JAVASCRIPT: &str = include_str!("../assets/web/assets/app.js");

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

/// Error returned when the local listener cannot start or serve.
#[derive(Debug)]
pub enum ServerError {
    Bind { port: u16, message: String },
    StoreUnavailable,
    Serve { message: String },
}

impl std::fmt::Display for ServerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ServerError::Bind { port, message } => {
                write!(f, "cannot bind 127.0.0.1:{port}: {message}")
            }
            ServerError::StoreUnavailable => f.write_str("durable store initialization failed"),
            ServerError::Serve { message } => write!(f, "local server failed: {message}"),
        }
    }
}

impl std::error::Error for ServerError {}

async fn compute_report(config: AppConfig, live: LiveDependencies) -> HealthReport {
    let mode = config.mode;
    let instance_id = crate::health::instance_identity(&config);
    match tokio::task::spawn_blocking(move || HealthReport::for_config(&config, &live)).await {
        Ok(report) => report,
        Err(_) => HealthReport {
            status: HealthStatus::Unconfigured,
            mode,
            instance_id,
            application_version: APPLICATION_VERSION,
            schema_version: STORE_SCHEMA_VERSION,
            domain_model_version: DOMAIN_MODEL_VERSION,
            store_configured: false,
            synthetic_isolated: false,
            remediation: Some(
                "Readiness report is temporarily unavailable; retry the request.".to_owned(),
            ),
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

async fn web_index(config: AppConfig, live: LiveDependencies) -> impl IntoResponse {
    let report = compute_report(config, live).await;
    let mode = report.mode.as_str();
    let status = report.status.as_str();
    let remediation = report
        .remediation
        .as_deref()
        .map(|message| format!("<p>Unconfigured: {}</p>", escape_html(message)))
        .unwrap_or_default();
    let runtime_status = format!(
        "<aside id=\"terminalq-runtime-status\" data-mode=\"{mode}\" data-status=\"{status}\" aria-live=\"polite\"><p>Mode: {mode}</p><p>Status: {status}</p>{remediation}</aside>"
    );
    let body = WEB_INDEX_HTML
        .replacen(
            "<div id=\"root\"></div>",
            &format!("{runtime_status}<div id=\"root\"></div>"),
            1,
        )
        .replacen("</body>", &format!("{BOOTSTRAP_RELAY_SCRIPT}</body>"), 1);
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
        ],
        WEB_APP_JAVASCRIPT,
    )
}

/// Builds the local router with a fresh fail-closed authentication state.
pub fn router(config: AppConfig, live: LiveDependencies) -> Router {
    let auth = AuthState::disabled(config.mode);
    router_with_auth(config, live, auth)
}

/// Builds the local router with launcher-provided one-time authentication.
pub fn router_with_auth(config: AppConfig, live: LiveDependencies, auth: AuthState) -> Router {
    router_with_optional_preferences(config, live, auth, None)
}

/// Builds the local router with durable preference and authorized reopen state.
pub fn router_with_auth_and_preferences(
    config: AppConfig,
    live: LiveDependencies,
    auth: AuthState,
    preferences: terminalq_store::preferences::PreferenceStore,
) -> Router {
    router_with_optional_preferences(config, live, auth, Some(preferences))
}

fn router_with_optional_preferences(
    config: AppConfig,
    live: LiveDependencies,
    auth: AuthState,
    preferences: Option<terminalq_store::preferences::PreferenceStore>,
) -> Router {
    let submission = match config.mode {
        crate::config::Mode::Synthetic => SyntheticSubmissionStore::from_isolated_paths(
            config.store_path(),
            config.live_root.join("store.sqlite3"),
        )
        .ok()
        .map(NightWireSubmissionService::new),
        crate::config::Mode::Live => None,
    };
    router_with_components(config, live, auth, preferences, submission)
}

fn router_with_components(
    config: AppConfig,
    live: LiveDependencies,
    auth: AuthState,
    preferences: Option<terminalq_store::preferences::PreferenceStore>,
    submission: Option<NightWireSubmissionService>,
) -> Router {
    let index_config = config.clone();
    let index_live = live.clone();
    let index = move || {
        let config = index_config.clone();
        let live = index_live.clone();
        async move { web_index(config, live).await }
    };

    let health_config = config.clone();
    let health_live = live.clone();
    let health = move || {
        let config = health_config.clone();
        let live = health_live.clone();
        async move {
            let report = compute_report(config, live).await;
            let body = serde_json::to_string(&report)
                .unwrap_or_else(|_| "{\"status\":\"error\"}".to_owned());
            (
                [
                    (CONTENT_TYPE, "application/json"),
                    (CACHE_CONTROL, "no-store"),
                ],
                body,
            )
        }
    };

    let diagnostics_config = config.clone();
    let diagnostics_live = live.clone();
    let diagnostics = move || {
        let config = diagnostics_config.clone();
        let live = diagnostics_live.clone();
        async move {
            let report = compute_report(config, live).await;
            let body = serde_json::to_string(&report).unwrap_or_else(|_| "{}".to_owned());
            (
                [
                    (CONTENT_TYPE, "application/json"),
                    (CACHE_CONTROL, "no-store"),
                ],
                body,
            )
        }
    };

    let mode_config = config;
    let mode = move || {
        let config = mode_config.clone();
        async move {
            let mode_label = config.mode.as_str();
            (
                [
                    (CONTENT_TYPE, "application/json"),
                    (CACHE_CONTROL, "no-store"),
                ],
                format!("{{\"mode\":\"{mode_label}\"}}"),
            )
        }
    };

    let submission_snapshot = submission.is_some();
    let protected_routes = if submission_snapshot {
        crate::routes::router_without_snapshot(auth.clone(), preferences)
    } else {
        match preferences {
            Some(preferences) => crate::routes::router_with_preferences(auth.clone(), preferences),
            None => crate::routes::router(auth.clone()),
        }
    };

    Router::new()
        .route("/", get(index))
        .route("/assets/app.js", get(web_app_javascript))
        .route("/api/v1/health", get(health))
        .route("/api/v1/diagnostics", get(diagnostics))
        .route("/api/v1/mode", get(mode))
        .merge(protected_routes)
        .merge(crate::submission::router(auth, submission))
        .layer(middleware::from_fn(crate::routes::enforce_local_request))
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
) -> Result<(), ServerError> {
    let auth = AuthState::disabled(config.mode);
    serve_on_with_auth(listener, config, live, auth).await
}

/// Serves with the one-time authentication state created by the launcher.
pub async fn serve_on_with_auth(
    listener: TcpListener,
    config: AppConfig,
    live: LiveDependencies,
    auth: AuthState,
) -> Result<(), ServerError> {
    let preferences = terminalq_store::preferences::PreferenceStore::open(config.store_path())
        .await
        .map_err(|_| ServerError::StoreUnavailable)?;
    let owner =
        PrincipalId::parse(LOCAL_OWNER_PRINCIPAL_ID).map_err(|_| ServerError::StoreUnavailable)?;
    let now: DateTime<Utc> = SystemTime::now().into();
    let created_at = now.to_rfc3339_opts(SecondsFormat::Secs, true);
    preferences
        .provision_owner_principal(&owner, LOCAL_OWNER_DISPLAY_NAME, &created_at)
        .await
        .map_err(|_| ServerError::StoreUnavailable)?;
    axum::serve(
        listener,
        router_with_auth_and_preferences(config, live, auth, preferences),
    )
    .await
    .map_err(|error| ServerError::Serve {
        message: error.to_string(),
    })
}
