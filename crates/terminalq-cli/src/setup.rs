//! Idempotent local environment preparation for `tq setup`.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use terminalq_api::config::{AppConfig, Mode};
use terminalq_api::health::APPLICATION_VERSION;
use terminalq_store::STORE_SCHEMA_VERSION;

/// Summary of environment preparation without private content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupReport {
    pub mode: Mode,
    pub home_exists: bool,
    pub config_created: bool,
    pub existing_state_preserved: bool,
}

fn create_if_absent(path: &Path, contents: &str) -> io::Result<bool> {
    match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(mut file) => {
            file.write_all(contents.as_bytes())?;
            Ok(true)
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(error) => Err(error),
    }
}

/// Prepares isolated synthetic and live directories and default configuration.
///
/// Repeating setup never overwrites configuration or application data.
pub fn prepare(config: &AppConfig) -> io::Result<SetupReport> {
    let preexisting = config.home.exists();
    fs::create_dir_all(&config.home)?;
    for root in [&config.synthetic_root, &config.live_root] {
        fs::create_dir_all(root.join("data"))?;
        fs::create_dir_all(root.join("cache"))?;
        fs::create_dir_all(root.join("runtime"))?;
    }
    let synthetic_config = "mode = \"synthetic\"\n";
    let live_config = "mode = \"live\"\n";
    let synthetic_created =
        create_if_absent(&config.synthetic_root.join("config.toml"), synthetic_config)?;
    let live_created = create_if_absent(&config.live_root.join("config.toml"), live_config)?;
    let marker = format!(
        "{{\"application_version\":\"{}\",\"schema_version\":{},\"default_mode\":\"synthetic\"}}\n",
        APPLICATION_VERSION, STORE_SCHEMA_VERSION
    );
    create_if_absent(&config.home.join("environment.json"), &marker)?;
    let selected_created = match config.mode {
        Mode::Synthetic => synthetic_created,
        Mode::Live => live_created,
    };
    Ok(SetupReport {
        mode: config.mode,
        home_exists: preexisting || config.home.is_dir(),
        config_created: selected_created,
        existing_state_preserved: preexisting,
    })
}
