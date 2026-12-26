//! CLI configuration resolution with explicit home, mode and port values.

use std::fmt;
use std::path::PathBuf;
use terminalq_api::config::{AppConfig, ConfigError, Mode};
use terminalq_api::health::LiveDependencies;
use terminalq_api::policy_guard::AllowedOrigin;

/// Default loopback port reserved for TerminalQ.
pub const DEFAULT_PORT: u16 = 7313;

/// CLI configuration error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliConfigError {
    Config(ConfigError),
    Port(String),
    AllowedOrigin { value: String, reason: String },
}

impl fmt::Display for CliConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CliConfigError::Config(error) => error.fmt(f),
            CliConfigError::Port(value) => {
                write!(f, "invalid port {value:?}; use an integer from 0 to 65535")
            }
            CliConfigError::AllowedOrigin { value, reason } => {
                write!(
                    f,
                    "invalid allowed origin {value:?}: {reason} (use an https://<hostname>[:port] origin without path, query, fragment, credentials, IP literal, or localhost)"
                )
            }
        }
    }
}

impl From<ConfigError> for CliConfigError {
    fn from(error: ConfigError) -> Self {
        CliConfigError::Config(error)
    }
}

/// Resolved CLI configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliConfig {
    pub app: AppConfig,
    pub port: u16,
    pub live: LiveDependencies,
    pub allowed_origin: Option<AllowedOrigin>,
}

impl CliConfig {
    fn resolve_common(
        home: Option<PathBuf>,
        mode: Option<&str>,
    ) -> Result<(AppConfig, LiveDependencies), CliConfigError> {
        let app = match mode {
            Some(value) => {
                let resolved_mode = Mode::parse(value)?;
                let resolved_home = home.unwrap_or_else(terminalq_api::config::env_home);
                AppConfig::new(resolved_home, resolved_mode)
            }
            None => {
                let env_config = AppConfig::from_env()?;
                let resolved_home = home.unwrap_or(env_config.home);
                AppConfig::new(resolved_home, env_config.mode)
            }
        };
        let live = LiveDependencies {
            opt_in: matches!(
                std::env::var("TERMINALQ_LIVE_OPT_IN").as_deref(),
                Ok("1") | Ok("true") | Ok("TRUE")
            ),
            endpoint: std::env::var("TERMINALQ_LIVE_ENDPOINT")
                .ok()
                .filter(|value| !value.trim().is_empty()),
        };
        Ok((app, live))
    }

    /// Resolves non-server command configuration without reading TERMINALQ_PORT.
    pub fn resolve_non_server(
        home: Option<PathBuf>,
        mode: Option<&str>,
    ) -> Result<Self, CliConfigError> {
        let (app, live) = Self::resolve_common(home, mode)?;
        Ok(Self {
            app,
            port: DEFAULT_PORT,
            live,
            allowed_origin: None,
        })
    }

    /// Resolves configuration from explicit overrides and environment defaults.
    pub fn resolve(
        home: Option<PathBuf>,
        mode: Option<&str>,
        port: Option<&str>,
    ) -> Result<Self, CliConfigError> {
        let (app, live) = Self::resolve_common(home, mode)?;
        let port = match port {
            Some(value) => parse_port(value)?,
            None => match std::env::var("TERMINALQ_PORT") {
                Ok(value) if !value.trim().is_empty() => parse_port(&value)?,
                Ok(_) | Err(std::env::VarError::NotPresent) => DEFAULT_PORT,
                Err(std::env::VarError::NotUnicode(_)) => {
                    return Err(CliConfigError::Port("<non-utf8>".to_owned()));
                }
            },
        };
        Ok(Self {
            app,
            port,
            live,
            allowed_origin: None,
        })
    }

    /// Resolves `tq start` configuration including opt-in `--allowed-origin` / `TERMINALQ_ALLOWED_ORIGIN`.
    pub fn resolve_start(
        home: Option<PathBuf>,
        mode: Option<&str>,
        port: Option<&str>,
        allowed_origin: Option<&str>,
    ) -> Result<Self, CliConfigError> {
        let mut config = Self::resolve(home, mode, port)?;
        let raw_origin = match allowed_origin {
            Some(value) => Some(value.to_owned()),
            None => match std::env::var("TERMINALQ_ALLOWED_ORIGIN") {
                Ok(value) if !value.trim().is_empty() => Some(value),
                Ok(_) | Err(std::env::VarError::NotPresent) => None,
                Err(std::env::VarError::NotUnicode(_)) => {
                    return Err(CliConfigError::AllowedOrigin {
                        value: "<non-utf8>".to_owned(),
                        reason: "environment variable TERMINALQ_ALLOWED_ORIGIN is not valid UTF-8"
                            .to_owned(),
                    });
                }
            },
        };
        config.allowed_origin = match raw_origin {
            Some(value) => Some(AllowedOrigin::parse(&value).map_err(|error| {
                CliConfigError::AllowedOrigin {
                    value,
                    reason: error.to_string(),
                }
            })?),
            None => None,
        };
        Ok(config)
    }
}

fn parse_port(value: &str) -> Result<u16, CliConfigError> {
    let trimmed = value.trim();
    if trimmed.is_empty() || !trimmed.chars().all(|ch| ch.is_ascii_digit()) {
        return Err(CliConfigError::Port(value.to_owned()));
    }
    trimmed
        .parse::<u16>()
        .map_err(|_| CliConfigError::Port(value.to_owned()))
}
