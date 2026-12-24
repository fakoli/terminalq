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

fn create_private_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder.create(path)
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(path)
    }
}

fn tighten_dir_permissions(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn tighten_file_permissions(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

fn create_if_absent(path: &Path, contents: &str) -> io::Result<bool> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let created = match options.open(path) {
        Ok(mut file) => {
            file.write_all(contents.as_bytes())?;
            true
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => false,
        Err(error) => return Err(error),
    };
    tighten_file_permissions(path)?;
    Ok(created)
}

/// Prepares isolated synthetic and live directories and default configuration.
///
/// Repeating setup never overwrites configuration or application data.
pub fn prepare(config: &AppConfig) -> io::Result<SetupReport> {
    let preexisting = config.home.exists();
    create_private_dir(&config.home)?;
    tighten_dir_permissions(&config.home)?;
    for root in [&config.synthetic_root, &config.live_root] {
        create_private_dir(root)?;
        tighten_dir_permissions(root)?;
        for leaf in ["data", "cache", "runtime"] {
            create_private_dir(&root.join(leaf))?;
            tighten_dir_permissions(&root.join(leaf))?;
        }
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
