//! Local Axum HTTP server for the TerminalQ browser application.

use crate::config::AppConfig;
use crate::health::{HealthReport, LiveDependencies};
use axum::Router;
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::response::Html;
use axum::routing::get;
use std::net::SocketAddr;
use std::sync::Arc;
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

/// Builds the local router serving chrome and public readiness endpoints.
pub fn router(config: AppConfig, live: LiveDependencies) -> Router {
    let report = HealthReport::for_config(&config, &live);
    let mode_label = report.chrome_mode_label();
    let health_body =
        serde_json::to_string(&report).unwrap_or_else(|_| "{\"status\":\"error\"}".to_owned());
    let arc_report = Arc::new(report);

    let index_report = Arc::clone(&arc_report);
    let index = move || {
        let report = Arc::clone(&index_report);
        async move {
            (
                [(CONTENT_TYPE, "text/html"), (CACHE_CONTROL, "no-store")],
                Html(format!(
                    "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>TerminalQ</title></head><body><main><h1>TerminalQ</h1><p data-mode=\"{mode}\" data-status=\"{status}\">Mode: {mode}</p><p>Status: {status}</p><p>Remediation: {remediation}</p><p>Local browser application scaffold.</p></main></body></html>",
                    mode = report.chrome_mode_label(),
                    status = report.status.as_str(),
                    remediation = report.remediation.as_deref().unwrap_or("none")
                )),
            )
        }
    };

    let health_body_index = health_body.clone();
    let health = move || {
        let body = health_body_index.clone();
        async move {
            (
                [
                    (CONTENT_TYPE, "application/json"),
                    (CACHE_CONTROL, "no-store"),
                ],
                body,
            )
        }
    };

    let diagnostics_report = Arc::clone(&arc_report);
    let diagnostics = move || {
        let report = Arc::clone(&diagnostics_report);
        async move {
            let body = serde_json::to_string(&serde_json::json!({
                "mode": report.chrome_mode_label(),
                "status": report.status,
                "application_version": report.application_version,
                "schema_version": report.schema_version,
                "domain_model_version": report.domain_model_version,
                "store_configured": report.store_configured,
                "remediation": report.remediation,
            }))
            .unwrap_or_else(|_| "{}".to_owned());
            (
                [
                    (CONTENT_TYPE, "application/json"),
                    (CACHE_CONTROL, "no-store"),
                ],
                body,
            )
        }
    };

    Router::new()
        .route("/", get(index))
        .route("/api/v1/health", get(health))
        .route("/api/v1/diagnostics", get(diagnostics))
        .merge(Router::new().route(
            "/api/v1/mode",
            get(move || {
                let mode_label = mode_label.to_owned();
                async move {
                    (
                        [
                            (CONTENT_TYPE, "application/json"),
                            (CACHE_CONTROL, "no-store"),
                        ],
                        format!("{{\"mode\":\"{mode_label}\"}}"),
                    )
                }
            }),
        ))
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

/// Binds and serves the local application until cancelled.
pub async fn serve(
    config: AppConfig,
    live: LiveDependencies,
    port: u16,
) -> Result<SocketAddr, ServerError> {
    let (listener, local) = bind(port).await?;
    let app = router(config, live);
    tokio::spawn(async move {
        if let Err(error) = axum::serve(listener, app).await {
            eprintln!("terminalq server error: {error}");
        }
    });
    Ok(local)
}

/// Serves the local application on an already-bound listener until shutdown.
pub async fn serve_on(
    listener: TcpListener,
    config: AppConfig,
    live: LiveDependencies,
) -> Result<(), ServerError> {
    axum::serve(listener, router(config, live))
        .await
        .map_err(|error| ServerError::Serve {
            message: error.to_string(),
        })
}
