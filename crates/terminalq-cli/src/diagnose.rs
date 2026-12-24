//! `tq diagnose`: readiness, versions, mode and actionable remediation.

use std::fmt;
use std::net::TcpListener;
use terminalq_api::config::AppConfig;
use terminalq_api::health::{HealthReport, HealthStatus, LiveDependencies};

/// Startup stage reported by diagnose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupStage {
    Prepared,
    Unconfigured,
}

impl fmt::Display for StartupStage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StartupStage::Prepared => f.write_str("prepared"),
            StartupStage::Unconfigured => f.write_str("unconfigured"),
        }
    }
}

/// Safe diagnose report; it checks metadata only and never reads private data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnoseReport {
    pub stage: StartupStage,
    pub mode: &'static str,
    pub application_version: &'static str,
    pub schema_version: u32,
    pub remediation: Option<String>,
}

/// Computes the diagnose report from filesystem metadata and mode settings.
pub fn diagnose(config: &AppConfig, live: &LiveDependencies, port: u16) -> DiagnoseReport {
    let report = HealthReport::for_config(config, live);
    let port_available = TcpListener::bind(("127.0.0.1", port)).is_ok();
    let stage = if report.status == HealthStatus::Ready && port_available {
        StartupStage::Prepared
    } else {
        StartupStage::Unconfigured
    };
    let remediation = match stage {
        StartupStage::Prepared => None,
        StartupStage::Unconfigured if report.status == HealthStatus::Ready => Some(format!(
            "Port 127.0.0.1:{port} is already in use; stop the process using it or run `tq start --port <free-port>`."
        )),
        StartupStage::Unconfigured => report.remediation.clone(),
    };
    DiagnoseReport {
        stage,
        mode: config.mode.as_str(),
        application_version: terminalq_api::health::APPLICATION_VERSION,
        schema_version: terminalq_store::STORE_SCHEMA_VERSION,
        remediation,
    }
}

/// Formats diagnose lines for terminal output.
pub fn format_report(report: &DiagnoseReport) -> Vec<String> {
    vec![
        format!("startup_stage: {}", report.stage),
        format!("application_version: {}", report.application_version),
        format!("schema_version: {}", report.schema_version),
        format!("mode: {}", report.mode),
        format!(
            "remediation: {}",
            report.remediation.as_deref().unwrap_or("none")
        ),
    ]
}
