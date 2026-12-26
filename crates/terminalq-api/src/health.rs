//! Health and readiness reporting shared by health, diagnostics and chrome.

use crate::config::{AppConfig, Mode};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::Serialize;
use std::net::ToSocketAddrs;
use std::time::SystemTime;
use terminalq_domain::DOMAIN_MODEL_VERSION;
use terminalq_store::STORE_SCHEMA_VERSION;

/// Application version reported consistently across surfaces.
pub const APPLICATION_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Health status vocabulary aligned strictly with `contracts/openapi.yaml#/components/schemas/Health`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthStatus {
    Ok,
    Degraded,
    Unconfigured,
}

impl HealthStatus {
    /// Stable lowercase label used in `/api/v1/health` and `/api/v1/diagnostics`.
    pub const fn as_str(self) -> &'static str {
        match self {
            HealthStatus::Ok => "ok",
            HealthStatus::Degraded => "degraded",
            HealthStatus::Unconfigured => "unconfigured",
        }
    }
}

/// Startup stage vocabulary aligned strictly with `contracts/openapi.yaml#/components/schemas/Health`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthStartupStage {
    Initializing,
    Migrating,
    Ready,
    Degraded,
    Failed,
}

impl HealthStartupStage {
    /// Stable lowercase label used in `Health.startup_stage` and HTML shell status injection.
    pub const fn as_str(self) -> &'static str {
        match self {
            HealthStartupStage::Initializing => "initializing",
            HealthStartupStage::Migrating => "migrating",
            HealthStartupStage::Ready => "ready",
            HealthStartupStage::Degraded => "degraded",
            HealthStartupStage::Failed => "failed",
        }
    }
}

/// Explicit live dependency description supplied by the runtime configuration.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LiveDependencies {
    pub opt_in: bool,
    pub endpoint: Option<String>,
}

/// Safe readiness report conforming strictly to `contracts/openapi.yaml#/components/schemas/Health`;
/// never includes credentials or private content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HealthReport {
    pub status: HealthStatus,
    pub mode: Mode,
    pub app_version: &'static str,
    pub schema_version: u32,
    pub startup_stage: HealthStartupStage,
    pub synthetic: bool,
    pub live_configured: bool,
    pub remediation: Vec<String>,
    pub generated_at: String,
    pub instance_id: String,
    pub domain_model_version: String,
    pub store_configured: bool,
    pub synthetic_isolated: bool,
}

/// Formats the domain model version string reported in `Health.domain_model_version`.
pub fn domain_model_version_label() -> String {
    format!("{DOMAIN_MODEL_VERSION}.0.0")
}

/// Formats the current UTC timestamp in canonical RFC 3339 seconds precision (`Z`).
pub fn current_utc_timestamp() -> String {
    let now: DateTime<Utc> = SystemTime::now().into();
    now.to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// Returns an opaque stable identifier for this terminalq home.
pub fn instance_identity(config: &AppConfig) -> String {
    let canonical = std::fs::canonicalize(&config.home).unwrap_or_else(|_| config.home.clone());
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in canonical.as_os_str().as_encoded_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

fn selected_config_matches_mode(config: &AppConfig) -> bool {
    let path = match config.mode {
        Mode::Synthetic => config.synthetic_root.join("config.toml"),
        Mode::Live => config.live_root.join("config.toml"),
    };
    let Ok(contents) = std::fs::read_to_string(&path) else {
        return false;
    };
    let Ok(value) = contents.parse::<toml::Value>() else {
        return false;
    };
    let Some(table) = value.as_table() else {
        return false;
    };
    table.get("mode").and_then(toml::Value::as_str) == Some(config.mode.as_str())
}

/// Returns true when the local live smoke endpoint accepts a TCP connection.
fn live_endpoint_available(endpoint: &str) -> bool {
    let Some(rest) = endpoint.strip_prefix("http://") else {
        return false;
    };
    let host_port = rest.split('/').next().unwrap_or("");
    let Ok(addrs) = host_port.to_socket_addrs() else {
        return false;
    };
    for addr in addrs {
        if !addr.ip().is_loopback() {
            continue;
        }
        if std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_millis(100))
            .is_ok()
        {
            return true;
        }
    }
    false
}

/// Returns actionable remediation for an unsafe or permission-drifted layout.
fn state_layout_remediation(config: &AppConfig) -> String {
    if config.state_paths_have_unsafe_entries() {
        "Remove symlinked or unsafe state paths (symlinks, hard links, or non-real entries) and replace them with real private directories and files, then run `tq setup` again.".to_owned()
    } else if config.state_paths_have_unreadable_entries() {
        "Managed state permissions block owner access; restore owner access manually with `chmod 700` for state directories and `chmod 600` for state files, then run `tq setup`.".to_owned()
    } else if config.state_paths_have_missing_entries() {
        "Run `tq setup` to recreate missing state directories and files.".to_owned()
    } else {
        "Run `tq setup` to restore private permissions (0700 directories, 0600 files) for managed state paths.".to_owned()
    }
}

impl HealthReport {
    /// Builds a report for the selected mode without reading private content.
    pub fn for_config(config: &AppConfig, live: &LiveDependencies) -> Self {
        let roots_real = [&config.synthetic_root, &config.live_root]
            .iter()
            .all(|root| {
                std::fs::symlink_metadata(root)
                    .map(|m| !m.file_type().is_symlink() && m.is_dir())
                    .unwrap_or(false)
            });
        let isolated =
            config.modes_are_isolated() && roots_real && config.modes_are_physically_isolated();
        let safe = config.state_paths_are_safe();
        let config_matches = if isolated && safe {
            selected_config_matches_mode(config)
        } else {
            true
        };
        let configured = isolated && safe && config_matches;
        let instance_id = instance_identity(config);
        let generated_at = current_utc_timestamp();
        let domain_model_version = domain_model_version_label();
        match config.mode {
            Mode::Synthetic => Self {
                status: if configured {
                    HealthStatus::Ok
                } else {
                    HealthStatus::Unconfigured
                },
                mode: config.mode,
                app_version: APPLICATION_VERSION,
                schema_version: STORE_SCHEMA_VERSION,
                startup_stage: if configured {
                    HealthStartupStage::Ready
                } else {
                    HealthStartupStage::Degraded
                },
                synthetic: true,
                live_configured: false,
                remediation: if configured {
                    Vec::new()
                } else if !safe {
                    vec![state_layout_remediation(config)]
                } else if !isolated && config.synthetic_root.is_dir() && config.live_root.is_dir() {
                    vec![
                        "Synthetic and live state roots are not physically isolated; replace symlinked state paths with separate directories and run `tq setup`."
                            .to_owned(),
                    ]
                } else if !config_matches {
                    vec![
                        "Configuration drift: the selected mode config.toml does not match the requested mode; restore its mode value or choose the matching --mode."
                            .to_owned(),
                    ]
                } else {
                    vec!["Run `tq setup` to prepare the synthetic environment.".to_owned()]
                },
                generated_at,
                instance_id,
                domain_model_version,
                store_configured: configured,
                synthetic_isolated: isolated,
            },
            Mode::Live => {
                let endpoint_text = live.endpoint.as_deref().map(str::trim);
                let endpoint_present = endpoint_text.is_some_and(|value| !value.is_empty());
                let endpoint_available = isolated
                    && safe
                    && config_matches
                    && live.opt_in
                    && endpoint_present
                    && endpoint_text.is_some_and(live_endpoint_available);
                let configured = endpoint_available;
                Self {
                    status: if configured {
                        HealthStatus::Ok
                    } else {
                        HealthStatus::Unconfigured
                    },
                    mode: config.mode,
                    app_version: APPLICATION_VERSION,
                    schema_version: STORE_SCHEMA_VERSION,
                    startup_stage: if configured {
                        HealthStartupStage::Ready
                    } else {
                        HealthStartupStage::Degraded
                    },
                    synthetic: false,
                    live_configured: configured,
                    remediation: if configured {
                        Vec::new()
                    } else if !safe {
                        vec![state_layout_remediation(config)]
                    } else if !isolated
                        && config.synthetic_root.is_dir()
                        && config.live_root.is_dir()
                    {
                        vec![
                            "Synthetic and live state roots are not physically isolated; replace symlinked state paths with separate directories and run `tq setup`."
                                .to_owned(),
                        ]
                    } else if !config.synthetic_root.is_dir() || !config.live_root.is_dir() {
                        vec!["Run `tq setup` to prepare the live environment.".to_owned()]
                    } else if !config_matches {
                        vec![
                            "Configuration drift: the selected mode config.toml does not match the requested mode; restore its mode value or choose the matching --mode."
                                .to_owned(),
                        ]
                    } else if live.opt_in && endpoint_present && !endpoint_available {
                        vec![
                            "Live endpoint is unavailable; start the local Anvil smoke adapter or use `--mode synthetic`."
                                .to_owned(),
                        ]
                    } else {
                        vec![
                            "Live mode is unconfigured: opt in to the local Anvil smoke adapter and provide its endpoint, or use `--mode synthetic`."
                                .to_owned(),
                        ]
                    },
                    generated_at,
                    instance_id,
                    domain_model_version,
                    store_configured: configured,
                    synthetic_isolated: isolated,
                }
            }
        }
    }

    /// Label visible in browser chrome; identical to health and diagnostics.
    pub fn chrome_mode_label(&self) -> &'static str {
        self.mode.as_str()
    }

    /// Status label injected into the HTML shell (`startup_stage == "ready"` when healthy,
    /// otherwise `status.as_str()`).
    pub const fn html_status_label(&self) -> &'static str {
        match self.status {
            HealthStatus::Ok => self.startup_stage.as_str(),
            HealthStatus::Degraded | HealthStatus::Unconfigured => self.status.as_str(),
        }
    }

    /// First actionable remediation message, when present.
    pub fn primary_remediation(&self) -> Option<&str> {
        self.remediation.first().map(String::as_str)
    }
}

/// Human-readable diagnostics lines sharing health truth.
pub fn diagnostic_lines(config: &AppConfig, live: &LiveDependencies) -> Vec<String> {
    let report = HealthReport::for_config(config, live);
    vec![
        format!("mode: {}", report.chrome_mode_label()),
        format!("status: {}", report.status.as_str()),
        format!("app_version: {}", report.app_version),
        format!("schema_version: {}", report.schema_version),
        format!("startup_stage: {}", report.startup_stage.as_str()),
        format!("domain_model_version: {}", report.domain_model_version),
        format!("store_configured: {}", report.store_configured),
        format!("synthetic_isolated: {}", report.synthetic_isolated),
        format!(
            "remediation: {}",
            report.primary_remediation().unwrap_or("none")
        ),
    ]
}
