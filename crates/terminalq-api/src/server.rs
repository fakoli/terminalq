//! Local Axum HTTP server for the TerminalQ browser application.

use crate::auth::AuthState;
use crate::config::AppConfig;
use crate::health::{APPLICATION_VERSION, HealthReport, HealthStatus, LiveDependencies};
use axum::Router;
use axum::http::HeaderValue;
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, SET_COOKIE};
use axum::middleware;
use axum::response::{Html, IntoResponse};
use axum::routing::get;
use std::net::SocketAddr;
use terminalq_domain::DOMAIN_MODEL_VERSION;
use terminalq_store::STORE_SCHEMA_VERSION;
use tokio::net::TcpListener;

/// Error returned when the local listener cannot start or serve.
#[derive(Debug)]
pub enum ServerError {
    Bind { port: u16, message: String },
    Serve { message: String },
}

impl std::fmt::Display for ServerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ServerError::Bind { port, message } => {
                write!(f, "cannot bind 127.0.0.1:{port}: {message}")
            }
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

/// Builds the local router with a fresh fail-closed authentication state.
pub fn router(config: AppConfig, live: LiveDependencies) -> Router {
    let mode = config.mode;
    let auth = AuthState::generate(mode).unwrap_or_else(|_| AuthState::disabled(mode));
    router_with_auth(config, live, auth)
}

/// Builds the local router with launcher-provided one-time authentication.
pub fn router_with_auth(config: AppConfig, live: LiveDependencies, auth: AuthState) -> Router {
    let index_config = config.clone();
    let index_live = live.clone();
    let index_auth = auth.clone();
    let index = move || {
        let config = index_config.clone();
        let live = index_live.clone();
        let auth = index_auth.clone();
        async move {
            let report = compute_report(config, live).await;
            let launch_secret = auth.pending_launch_secret();
            let bootstrap_script = if launch_secret.is_some() {
                r#"<script>fetch("/api/v1/session/bootstrap",{method:"POST",credentials:"same-origin"}).then(response=>{if(response.ok){location.reload()}})</script>"#
            } else {
                ""
            };
            let mut response = (
                [(CONTENT_TYPE, "text/html"), (CACHE_CONTROL, "no-store")],
                Html(format!(
                    "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>TerminalQ</title></head><body><main><h1>TerminalQ</h1><p data-mode=\"{mode}\" data-status=\"{status}\">Mode: {mode}</p><p>Status: {status}</p><p>Remediation: {remediation}</p><p>Local browser application scaffold.</p></main>{bootstrap_script}</body></html>",
                    mode = report.chrome_mode_label(),
                    status = report.status.as_str(),
                    remediation = report.remediation.as_deref().unwrap_or("none")
                )),
            )
                .into_response();
            if let Some(secret) = launch_secret {
                let cookie = format!(
                    "tq_bootstrap={secret}; HttpOnly; SameSite=Strict; Path=/api/v1/session/bootstrap"
                );
                if let Ok(value) = HeaderValue::from_str(&cookie) {
                    response.headers_mut().insert(SET_COOKIE, value);
                }
            }
            response
        }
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

    Router::new()
        .route("/", get(index))
        .route("/api/v1/health", get(health))
        .route("/api/v1/diagnostics", get(diagnostics))
        .route("/api/v1/mode", get(mode))
        .merge(crate::routes::router(auth))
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
    let mode = config.mode;
    let auth = AuthState::generate(mode).unwrap_or_else(|_| AuthState::disabled(mode));
    serve_on_with_auth(listener, config, live, auth).await
}

/// Serves with the one-time authentication state created by the launcher.
pub async fn serve_on_with_auth(
    listener: TcpListener,
    config: AppConfig,
    live: LiveDependencies,
    auth: AuthState,
) -> Result<(), ServerError> {
    axum::serve(listener, router_with_auth(config, live, auth))
        .await
        .map_err(|error| ServerError::Serve {
            message: error.to_string(),
        })
}
