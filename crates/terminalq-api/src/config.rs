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
            Ok(value) => Mode::parse(&value)?,
            Err(std::env::VarError::NotPresent) => Mode::Synthetic,
            Err(std::env::VarError::NotUnicode(_)) => {
                return Err(ConfigError::InvalidMode("<non-unicode>".to_owned()));
            }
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

    /// True when managed state permissions omit owner access needed for repair.
    pub fn state_paths_have_unreadable_entries(&self) -> bool {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut paths: Vec<std::path::PathBuf> = vec![
                self.home.clone(),
                self.synthetic_root.clone(),
                self.live_root.clone(),
                self.home.join("environment.json"),
            ];
            for root in [&self.synthetic_root, &self.live_root] {
                for leaf in ["data", "cache", "runtime"] {
                    paths.push(root.join(leaf));
                }
                paths.push(root.join("config.toml"));
                paths.push(root.join("store.sqlite3"));
            }
            paths.iter().any(|path| {
                std::fs::symlink_metadata(path)
                    .map(|metadata| {
                        let needed = if metadata.is_dir() { 0o500 } else { 0o600 };
                        metadata.permissions().mode() & needed != needed
                    })
                    .unwrap_or(false)
            })
        }
        #[cfg(not(unix))]
        {
            false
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
    /// directories beneath the canonical home directory.
    pub fn modes_are_physically_isolated(&self) -> bool {
        match (
            std::fs::canonicalize(&self.home),
            std::fs::canonicalize(&self.synthetic_root),
            std::fs::canonicalize(&self.live_root),
        ) {
            (Ok(home), Ok(synthetic), Ok(live)) => {
                synthetic.starts_with(&home)
                    && live.starts_with(&home)
                    && synthetic != live
                    && !synthetic.starts_with(&live)
                    && !live.starts_with(&synthetic)
            }
            _ => false,
        }
    }

    /// True when state paths are real, non-symlinked, singly-linked entries
    /// under the canonical home directory with private permissions.
    pub fn state_paths_are_safe(&self) -> bool {
        let dir_private = |m: &std::fs::Metadata| {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                m.permissions().mode() & 0o777 == 0o700
            }
            #[cfg(not(unix))]
            {
                let _ = m;
                true
            }
        };
        let file_private = |m: &std::fs::Metadata| {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                m.permissions().mode() & 0o777 == 0o600
            }
            #[cfg(not(unix))]
            {
                let _ = m;
                true
            }
        };
        let home_safe = std::fs::symlink_metadata(&self.home)
            .map(|m| !m.file_type().is_symlink() && m.is_dir() && dir_private(&m))
            .unwrap_or(false);
        let roots_safe = [&self.synthetic_root, &self.live_root].iter().all(|root| {
            std::fs::symlink_metadata(root)
                .map(|m| !m.file_type().is_symlink() && m.is_dir() && dir_private(&m))
                .unwrap_or(false)
        });
        let managed_dirs_safe = [&self.synthetic_root, &self.live_root].iter().all(|root| {
            ["data", "cache", "runtime"].iter().all(|leaf| {
                std::fs::symlink_metadata(root.join(leaf))
                    .map(|m| !m.file_type().is_symlink() && m.is_dir() && dir_private(&m))
                    .unwrap_or(false)
            })
        });
        let environment_safe = std::fs::symlink_metadata(self.home.join("environment.json"))
            .map(|m| {
                !m.file_type().is_symlink() && m.is_file() && file_private(&m) && {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::MetadataExt;
                        m.nlink() == 1
                    }
                    #[cfg(not(unix))]
                    {
                        true
                    }
                }
            })
            .unwrap_or(false);
        let stores_safe = [
            self.synthetic_root.join("store.sqlite3"),
            self.live_root.join("store.sqlite3"),
        ]
        .iter()
        .all(|path| match std::fs::symlink_metadata(path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
            Ok(metadata) => {
                !metadata.file_type().is_symlink()
                    && metadata.is_file()
                    && file_private(&metadata)
                    && {
                        #[cfg(unix)]
                        {
                            use std::os::unix::fs::MetadataExt;
                            metadata.nlink() == 1
                        }
                        #[cfg(not(unix))]
                        {
                            true
                        }
                    }
                    && match (
                        std::fs::canonicalize(&self.home),
                        std::fs::canonicalize(path),
                    ) {
                        (Ok(home), Ok(store)) => store.starts_with(&home),
                        _ => false,
                    }
            }
            Err(_) => false,
        });
        let active_root = self.active_root();
        let config_specs = [
            (
                &self.synthetic_root,
                self.synthetic_root.join("config.toml"),
            ),
            (&self.live_root, self.live_root.join("config.toml")),
        ];
        let config_safe = config_specs.iter().all(|(_, path)| {
            std::fs::symlink_metadata(path)
                .map(|m| {
                    !m.file_type().is_symlink() && m.is_file() && file_private(&m) && {
                        #[cfg(unix)]
                        {
                            use std::os::unix::fs::MetadataExt;
                            m.nlink() == 1
                        }
                        #[cfg(not(unix))]
                        {
                            true
                        }
                    }
                })
                .unwrap_or(false)
        });
        let containment = match (
            std::fs::canonicalize(&self.home),
            std::fs::canonicalize(&active_root),
            std::fs::canonicalize(&self.config_path),
        ) {
            (Ok(home), Ok(root), Ok(config)) => {
                let root_real = std::fs::symlink_metadata(&active_root)
                    .map(|m| !m.file_type().is_symlink() && m.is_dir())
                    .unwrap_or(false);
                let both_configs_contained = config_specs.iter().all(|(root_path, config_path)| {
                    match (
                        std::fs::canonicalize(root_path),
                        std::fs::canonicalize(config_path),
                    ) {
                        (Ok(root_canon), Ok(config_canon)) => {
                            root_canon.starts_with(&home)
                                && config_canon.starts_with(&home)
                                && config_canon.parent() == Some(root_canon.as_path())
                                && config_canon.file_name() == config_path.file_name()
                        }
                        _ => false,
                    }
                });
                root_real
                    && both_configs_contained
                    && root.starts_with(&home)
                    && config.starts_with(&home)
                    && config.parent() == Some(root.as_path())
                    && config.file_name() == self.config_path.file_name()
            }
            _ => false,
        };
        home_safe
            && roots_safe
            && managed_dirs_safe
            && environment_safe
            && stores_safe
            && config_safe
            && containment
    }

    /// True when any setup-managed directory, configuration or marker is absent.
    pub fn state_paths_have_missing_entries(&self) -> bool {
        let mut required = vec![
            self.home.clone(),
            self.synthetic_root.clone(),
            self.live_root.clone(),
            self.home.join("environment.json"),
            self.synthetic_root.join("config.toml"),
            self.live_root.join("config.toml"),
        ];
        for root in [&self.synthetic_root, &self.live_root] {
            for leaf in ["data", "cache", "runtime"] {
                required.push(root.join(leaf));
            }
        }
        required.iter().any(|path| {
            matches!(
                std::fs::symlink_metadata(path),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound
            )
        })
    }

    /// True when any existing managed entry is a symlink, wrong file type or hard link.
    pub fn state_paths_have_unsafe_entries(&self) -> bool {
        let mut dir_entries = vec![
            self.home.clone(),
            self.synthetic_root.clone(),
            self.live_root.clone(),
        ];
        for root in [&self.synthetic_root, &self.live_root] {
            for leaf in ["data", "cache", "runtime"] {
                dir_entries.push(root.join(leaf));
            }
        }
        let dir_unsafe = dir_entries.iter().any(|path| {
            std::fs::symlink_metadata(path)
                .map(|m| m.file_type().is_symlink() || !m.is_dir())
                .unwrap_or(false)
        });
        let file_entries = [
            self.home.join("environment.json"),
            self.synthetic_root.join("config.toml"),
            self.live_root.join("config.toml"),
            self.synthetic_root.join("store.sqlite3"),
            self.live_root.join("store.sqlite3"),
        ];
        let file_unsafe = file_entries.iter().any(|path| {
            std::fs::symlink_metadata(path)
                .map(|m| {
                    m.file_type().is_symlink() || !m.is_file() || {
                        #[cfg(unix)]
                        {
                            use std::os::unix::fs::MetadataExt;
                            m.nlink() != 1
                        }
                        #[cfg(not(unix))]
                        {
                            false
                        }
                    }
                })
                .unwrap_or(false)
        });
        dir_unsafe || file_unsafe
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
