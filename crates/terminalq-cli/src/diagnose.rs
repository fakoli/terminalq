//! `tq diagnose`: readiness, versions, mode and actionable remediation.

use std::fmt;
use terminalq_api::config::{AppConfig, Mode};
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
pub fn diagnose(config: &AppConfig, live: &LiveDependencies) -> DiagnoseReport {
    let report = HealthReport::for_config(config, live);
    let safe = config.state_paths_are_safe();
    let prepared = safe && report.status == HealthStatus::Ready;
    let stage = if prepared {
        StartupStage::Prepared
    } else {
        StartupStage::Unconfigured
    };
    let remediation = match stage {
        StartupStage::Prepared => None,
        StartupStage::Unconfigured if !safe => {
            let isolation = report
                .remediation
                .clone()
                .filter(|message| message.contains("physically isolated"));
            let roots_real = [&config.synthetic_root, &config.live_root].iter().all(|root| {
                std::fs::symlink_metadata(root)
                    .map(|m| !m.file_type().is_symlink() && m.is_dir())
                    .unwrap_or(false)
            });
            isolation.or_else(|| {
                if roots_real {
                    Some(
                        "Run `tq setup` to replace symlinked or unsafe state paths with real private directories and files."
                            .to_owned(),
                    )
                } else {
                    report.remediation.clone().or_else(|| {
                        Some("Run `tq setup` to prepare the selected mode environment.".to_owned())
                    })
                }
            })
        }
        StartupStage::Unconfigured => report.remediation.clone().or_else(|| {
            if config.mode == Mode::Live {
                Some(
                    "Live mode is unconfigured: opt in to the local Anvil smoke adapter and provide its endpoint, or use `--mode synthetic`."
                        .to_owned(),
                )
            } else {
                Some("Run `tq setup` to prepare the selected mode environment.".to_owned())
            }
        }),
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
