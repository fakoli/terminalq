//! `tq start`: bind 127.0.0.1, report readiness and serve the browser app.

use crate::setup;
use std::io::{self, Write};
use terminalq_api::auth::AuthState;
use terminalq_api::config::AppConfig;
use terminalq_api::health::{HealthReport, HealthStatus, LiveDependencies};
use terminalq_api::server::{ServerError, bind, serve_on_with_auth};

/// Starts the local application, printing one readiness line before serving.
pub fn run_blocking(config: &AppConfig, live: &LiveDependencies, port: u16) -> Result<(), String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("cannot start async runtime: {error}"))?;
    runtime.block_on(async {
        setup::prepare(config).map_err(|error| format!("setup failed: {error}"))?;
        let (auth, _bootstrap_secret) = AuthState::generate(config.mode)
            .map_err(|error| format!("cannot initialize local authentication: {error}"))?;
        let (listener, local) = bind(port)
            .await
            .map_err(|error: ServerError| error.to_string())?;
        {
            let mut stdout = io::stdout().lock();
            let report = HealthReport::for_config(config, live);
            match report.status {
                HealthStatus::Ready => {
                    writeln!(
                        stdout,
                        "TerminalQ ready: http://{local} mode={} status=ready",
                        config.mode.as_str()
                    )
                    .map_err(|error| format!("cannot write readiness: {error}"))?;
                }
                HealthStatus::Unconfigured => {
                    writeln!(
                        stdout,
                        "TerminalQ unconfigured: http://{local} mode={} status=unconfigured remediation={}",
                        config.mode.as_str(),
                        report.remediation.as_deref().unwrap_or("none")
                    )
                    .map_err(|error| format!("cannot write readiness: {error}"))?;
                }
            }
            stdout
                .flush()
                .map_err(|error| format!("cannot flush readiness: {error}"))?;
        }
        serve_on_with_auth(listener, config.clone(), live.clone(), auth)
            .await
            .map_err(|error| error.to_string())?;
        Ok::<(), String>(())
    })
}
