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

fn reject_unsafe_dir(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "state directory must be a real directory, not a symlink or file",
                ));
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    Ok(())
}

fn reject_unsafe_file(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "state file must be a real file, not a symlink or directory",
                ));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if metadata.nlink() != 1 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "state file must not be hard-linked to another path",
                    ));
                }
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    Ok(())
}

fn create_private_dir(path: &Path) -> io::Result<()> {
    reject_unsafe_dir(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder.create(path)?;
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(path)?;
    }
    reject_unsafe_dir(path)
}

struct SetupLock {
    _file: fs::File,
}

fn acquire_setup_lock(home: &Path) -> io::Result<SetupLock> {
    let path = home.join(".setup.lock");
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.file_type().is_symlink() || metadata.is_dir() => {
            if metadata.is_dir() {
                fs::remove_dir(&path)?;
            } else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "setup lock must be a real file, not a symlink",
                ));
            }
        }
        Ok(metadata) if !metadata.is_file() => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "setup lock must be a real file",
            ));
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(&path)?;
    tighten_file_permissions(&path)?;
    for _ in 0..2000 {
        match file.try_lock() {
            Ok(()) => return Ok(SetupLock { _file: file }),
            Err(std::fs::TryLockError::WouldBlock) => {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(std::fs::TryLockError::Error(error)) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        "setup lock remained busy for another process",
    ))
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
    reject_unsafe_file(path)?;
    if path.exists() {
        tighten_file_permissions(path)?;
        return Ok(false);
    }
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("state");
    let temp_name = format!(".{file_name}.tmp-{}-{nonce}", std::process::id());
    let temp_path = path.with_file_name(temp_name);
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut temp_file = options.open(&temp_path)?;
    if let Err(error) = temp_file.write_all(contents.as_bytes()) {
        let _ = fs::remove_file(&temp_path);
        return Err(error);
    }
    drop(temp_file);
    let created = match fs::hard_link(&temp_path, path) {
        Ok(()) => true,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => false,
        Err(error) => {
            let _ = fs::remove_file(&temp_path);
            return Err(error);
        }
    };
    let _ = fs::remove_file(&temp_path);
    reject_unsafe_file(path)?;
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
    let _lock = acquire_setup_lock(&config.home)?;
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
    let canonical_home = fs::canonicalize(&config.home)?;
    for root in [&config.synthetic_root, &config.live_root] {
        let store = root.join("store.sqlite3");
        match fs::symlink_metadata(&store) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Ok(metadata) => {
                if metadata.file_type().is_symlink() || !metadata.is_file() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "state store must be a real file, not a symlink or directory",
                    ));
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    if metadata.nlink() != 1 {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "state store must not be hard-linked to another path",
                        ));
                    }
                }
                let canonical_store = fs::canonicalize(&store)?;
                let canonical_root = fs::canonicalize(root)?;
                if !canonical_store.starts_with(&canonical_home)
                    || canonical_store.parent() != Some(canonical_root.as_path())
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "state store must remain inside its mode root",
                    ));
                }
                tighten_file_permissions(&store)?;
            }
            Err(error) => return Err(error),
        }
    }
    let marker = format!(
        "{{\"application_version\":\"{}\",\"schema_version\":{},\"default_mode\":\"synthetic\"}}\n",
        APPLICATION_VERSION, STORE_SCHEMA_VERSION
    );
    create_if_absent(&config.home.join("environment.json"), &marker)?;
    let synthetic_canonical = fs::canonicalize(&config.synthetic_root)?;
    let live_canonical = fs::canonicalize(&config.live_root)?;
    if synthetic_canonical == live_canonical
        || synthetic_canonical.starts_with(&live_canonical)
        || live_canonical.starts_with(&synthetic_canonical)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "synthetic and live state roots must be physically isolated directories",
        ));
    }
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
