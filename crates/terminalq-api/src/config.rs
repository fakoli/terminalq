//! Mode selection, isolated state paths and configuration loading.

use serde::Serialize;
use std::fmt;
use std::path::{Path, PathBuf};

/// Operating mode. Synthetic is the startup default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Synthetic,
    Live,
}

impl Mode {
    /// Stable lowercase label used in health, diagnostics and chrome.
    pub const fn as_str(self) -> &'static str {
        match self {
            Mode::Synthetic => "synthetic",
            Mode::Live => "live",
        }
    }

    /// Parses an explicit mode label.
    pub fn parse(value: &str) -> Result<Self, ConfigError> {
        match value.trim().to_ascii_lowercase().as_str() {
            "synthetic" => Ok(Mode::Synthetic),
            "live" => Ok(Mode::Live),
            other => Err(ConfigError::InvalidMode(other.to_owned())),
        }
    }
}

/// Configuration or environment error with actionable safe text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    InvalidMode(String),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::InvalidMode(value) => {
                write!(f, "unsupported mode {value:?}; use synthetic or live")
            }
        }
    }
}

impl std::error::Error for ConfigError {}

/// Resolved application configuration with isolated synthetic and live paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppConfig {
    pub mode: Mode,
    pub home: PathBuf,
    pub synthetic_root: PathBuf,
    pub live_root: PathBuf,
    pub config_path: PathBuf,
}

impl AppConfig {
    /// Loads configuration from the environment, defaulting to synthetic mode.
    ///
    /// Recognised variables: `TERMINALQ_HOME`, `TERMINALQ_MODE`.
    pub fn from_env() -> Result<Self, ConfigError> {
        let home = env_home();
        let mode = match std::env::var("TERMINALQ_MODE") {
            Ok(value) if !value.trim().is_empty() => Mode::parse(&value)?,
            _ => Mode::Synthetic,
        };
        Ok(Self::new(home, mode))
    }

    /// Builds configuration rooted at `home` with an explicit mode.
    pub fn new(home: impl AsRef<Path>, mode: Mode) -> Self {
        let home = home.as_ref().to_path_buf();
        let synthetic_root = home.join("synthetic");
        let live_root = home.join("live");
        let config_path = match mode {
            Mode::Synthetic => synthetic_root.join("config.toml"),
            Mode::Live => live_root.join("config.toml"),
        };
        Self {
            mode,
            home,
            synthetic_root,
            live_root,
            config_path,
        }
    }

    /// Root directory holding the selected mode's state.
    pub fn active_root(&self) -> &Path {
        match self.mode {
            Mode::Synthetic => &self.synthetic_root,
            Mode::Live => &self.live_root,
        }
    }

    /// Durable store location for the selected mode.
    pub fn store_path(&self) -> PathBuf {
        self.active_root().join("store.sqlite3")
    }

    /// Cache directory for the selected mode.
    pub fn cache_dir(&self) -> PathBuf {
        self.active_root().join("cache")
    }

    /// Directory holding runtime lifecycle metadata for the selected mode.
    pub fn runtime_dir(&self) -> PathBuf {
        self.active_root().join("runtime")
    }

    /// True when the synthetic and live state roots are disjoint siblings.
    pub fn modes_are_isolated(&self) -> bool {
        self.synthetic_root != self.live_root
            && self.synthetic_root.parent() == Some(self.home.as_path())
            && self.live_root.parent() == Some(self.home.as_path())
    }

    /// True when both existing mode roots resolve to distinct, non-nested real
    /// directories after canonicalization.
    pub fn modes_are_physically_isolated(&self) -> bool {
        match (
            std::fs::canonicalize(&self.synthetic_root),
            std::fs::canonicalize(&self.live_root),
        ) {
            (Ok(synthetic), Ok(live)) => {
                synthetic != live && !synthetic.starts_with(&live) && !live.starts_with(&synthetic)
            }
            _ => false,
        }
    }
}

/// Resolves the default home from `TERMINALQ_HOME` or `HOME`.
pub fn env_home() -> PathBuf {
    if let Some(home) = std::env::var_os("TERMINALQ_HOME") {
        let path = PathBuf::from(home);
        if !path.as_os_str().is_empty() {
            return path;
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        let path = PathBuf::from(home);
        if !path.as_os_str().is_empty() {
            return path.join(".terminalq-standalone");
        }
    }
    PathBuf::from(".terminalq-standalone")
}
