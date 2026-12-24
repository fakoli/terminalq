//! Health and readiness reporting shared by health, diagnostics and chrome.

use crate::config::{AppConfig, Mode};
use serde::Serialize;
use std::net::ToSocketAddrs;
use terminalq_domain::DOMAIN_MODEL_VERSION;
use terminalq_store::STORE_SCHEMA_VERSION;

/// Application version reported consistently across surfaces.
pub const APPLICATION_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Health status vocabulary shared with diagnostics and browser chrome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthStatus {
    Ready,
    Unconfigured,
}

impl HealthStatus {
    /// Stable lowercase label used in health, diagnostics and chrome.
    pub const fn as_str(self) -> &'static str {
        match self {
            HealthStatus::Ready => "ready",
            HealthStatus::Unconfigured => "unconfigured",
        }
    }
}

/// Explicit live dependency description supplied by the runtime configuration.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LiveDependencies {
    pub opt_in: bool,
    pub endpoint: Option<String>,
}

/// Safe readiness report; never includes credentials or private content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HealthReport {
    pub status: HealthStatus,
    pub mode: Mode,
    pub instance_id: String,
    pub application_version: &'static str,
    pub schema_version: u32,
    pub domain_model_version: u32,
    pub store_configured: bool,
    pub synthetic_isolated: bool,
    pub remediation: Option<String>,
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

fn strip_toml_comment(line: &str) -> &str {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (index, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match quote {
            Some(active) => {
                if ch == '\\' && active == '"' {
                    escaped = true;
                } else if ch == active {
                    quote = None;
                }
            }
            None => {
                if ch == '"' || ch == '\'' {
                    quote = Some(ch);
                } else if ch == '#' {
                    return &line[..index];
                }
            }
        }
    }
    line
}

fn selected_config_matches_mode(config: &AppConfig) -> bool {
    let path = match config.mode {
        Mode::Synthetic => config.synthetic_root.join("config.toml"),
        Mode::Live => config.live_root.join("config.toml"),
    };
    let Ok(contents) = std::fs::read_to_string(&path) else {
        return false;
    };
    let expected = config.mode.as_str();
    let mut found = 0;
    let mut top_level = true;
    for line in contents.lines() {
        let line = strip_toml_comment(line);
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('[') {
            top_level = false;
            continue;
        }
        if !top_level {
            continue;
        }
        let Some(rest) = trimmed.strip_prefix("mode") else {
            continue;
        };
        let rest = rest.trim_start();
        let Some(value) = rest.strip_prefix('=') else {
            continue;
        };
        found += 1;
        let value = value.trim();
        let value = if let Some(inner) = value
            .strip_prefix('"')
            .and_then(|part| part.strip_suffix('"'))
        {
            inner
        } else if let Some(inner) = value
            .strip_prefix('\'')
            .and_then(|part| part.strip_suffix('\''))
        {
            inner
        } else {
            return false;
        };
        if value != expected {
            return false;
        }
    }
    found == 1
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
        let config_matches = selected_config_matches_mode(config);
        let configured = isolated && safe && config_matches;
        let instance_id = instance_identity(config);
        match config.mode {
            Mode::Synthetic => Self {
                status: if configured {
                    HealthStatus::Ready
                } else {
                    HealthStatus::Unconfigured
                },
                mode: config.mode,
                instance_id,
                application_version: APPLICATION_VERSION,
                schema_version: STORE_SCHEMA_VERSION,
                domain_model_version: DOMAIN_MODEL_VERSION,
                store_configured: configured,
                synthetic_isolated: isolated,
                remediation: if configured {
                    None
                } else if !safe {
                    Some(state_layout_remediation(config))
                } else if !isolated && config.synthetic_root.is_dir() && config.live_root.is_dir() {
                    Some(
                        "Synthetic and live state roots are not physically isolated; replace symlinked state paths with separate directories and run `tq setup`."
                            .to_owned(),
                    )
                } else if !config_matches {
                    Some(
                        "Configuration drift: the selected mode config.toml does not match the requested mode; restore its mode value or choose the matching --mode."
                            .to_owned(),
                    )
                } else {
                    Some("Run `tq setup` to prepare the synthetic environment.".to_owned())
                },
            },
            Mode::Live => {
                let endpoint_present = live
                    .endpoint
                    .as_deref()
                    .is_some_and(|value| !value.trim().is_empty());
                let endpoint_available = live
                    .endpoint
                    .as_deref()
                    .filter(|value| !value.trim().is_empty())
                    .is_some_and(live_endpoint_available);
                let configured = isolated
                    && safe
                    && config_matches
                    && live.opt_in
                    && endpoint_present
                    && endpoint_available;
                Self {
                    status: if configured {
                        HealthStatus::Ready
                    } else {
                        HealthStatus::Unconfigured
                    },
                    mode: config.mode,
                    instance_id,
                    application_version: APPLICATION_VERSION,
                    schema_version: STORE_SCHEMA_VERSION,
                    domain_model_version: DOMAIN_MODEL_VERSION,
                    store_configured: configured,
                    synthetic_isolated: isolated,
                    remediation: if configured {
                        None
                    } else if !safe {
                        Some(state_layout_remediation(config))
                    } else if !isolated
                        && config.synthetic_root.is_dir()
                        && config.live_root.is_dir()
                    {
                        Some(
                            "Synthetic and live state roots are not physically isolated; replace symlinked state paths with separate directories and run `tq setup`."
                                .to_owned(),
                        )
                    } else if !config.synthetic_root.is_dir() || !config.live_root.is_dir() {
                        Some("Run `tq setup` to prepare the live environment.".to_owned())
                    } else if !config_matches {
                        Some(
                            "Configuration drift: the selected mode config.toml does not match the requested mode; restore its mode value or choose the matching --mode."
                                .to_owned(),
                        )
                    } else if live.opt_in && endpoint_present && !endpoint_available {
                        Some(
                            "Live endpoint is unavailable; start the local Anvil smoke adapter or use `--mode synthetic`."
                                .to_owned(),
                        )
                    } else {
                        Some(
                            "Live mode is unconfigured: opt in to the local Anvil smoke adapter and provide its endpoint, or use `--mode synthetic`."
                                .to_owned(),
                        )
                    },
                }
            }
        }
    }

    /// Label visible in browser chrome; identical to health and diagnostics.
    pub fn chrome_mode_label(&self) -> &'static str {
        self.mode.as_str()
    }
}

/// Human-readable diagnostics lines sharing health truth.
pub fn diagnostic_lines(config: &AppConfig, live: &LiveDependencies) -> Vec<String> {
    let report = HealthReport::for_config(config, live);
    vec![
        format!("mode: {}", report.chrome_mode_label()),
        format!("status: {:?}", report.status).to_lowercase(),
        format!("application_version: {}", report.application_version),
        format!("schema_version: {}", report.schema_version),
        format!("domain_model_version: {}", report.domain_model_version),
        format!("store_configured: {}", report.store_configured),
        format!("synthetic_isolated: {}", report.synthetic_isolated),
        format!(
            "remediation: {}",
            report.remediation.as_deref().unwrap_or("none")
        ),
    ]
}
