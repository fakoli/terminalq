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

pub(crate) fn reject_unsafe_dir(path: &Path) -> io::Result<()> {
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

#[cfg(unix)]
fn remove_matching_temp_links(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return Ok(());
    };
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    let Some(name) = path.file_name().and_then(|value| value.to_str()) else {
        return Ok(());
    };
    let prefix = format!(".{name}.tmp-");
    let Ok(entries) = fs::read_dir(parent) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let entry_name = entry.file_name();
        let Some(entry_name) = entry_name.to_str() else {
            continue;
        };
        if !entry_name.starts_with(&prefix) {
            continue;
        }
        let entry_path = entry.path();
        if let Ok(temp_metadata) = fs::symlink_metadata(&entry_path) {
            if !temp_metadata.file_type().is_symlink()
                && temp_metadata.is_file()
                && temp_metadata.dev() == metadata.dev()
                && temp_metadata.ino() == metadata.ino()
            {
                let _ = fs::remove_file(&entry_path);
            }
        }
    }
    Ok(())
}

fn reject_unsafe_file(path: &Path) -> io::Result<()> {
    let mut attempt = 0;
    loop {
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
                        if attempt == 0 {
                            let _ = remove_matching_temp_links(path);
                            attempt = 1;
                            continue;
                        }
                        if attempt < 99 {
                            attempt += 1;
                            std::thread::sleep(std::time::Duration::from_millis(1));
                            continue;
                        }
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "state file must not be hard-linked to another path",
                        ));
                    }
                }
                return Ok(());
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        }
    }
}

pub(crate) fn create_private_dir(path: &Path) -> io::Result<()> {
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

#[cfg(unix)]
fn open_nofollow(path: &Path, directory: bool) -> io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut options = OpenOptions::new();
    options.read(true);
    let mut flags = libc::O_NOFOLLOW | libc::O_CLOEXEC;
    if directory {
        flags |= libc::O_DIRECTORY;
    }
    options.custom_flags(flags);
    options.open(path)
}

pub(crate) fn tighten_dir_permissions(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let file = open_nofollow(path, true)?;
        if !file.metadata()?.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "state directory must be a real directory",
            ));
        }
        file.set_permissions(fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn tighten_file_permissions(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let mut attempt = 0;
        loop {
            let file = open_nofollow(path, false)?;
            let metadata = file.metadata()?;
            if !metadata.is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "state file must be a real single-link file",
                ));
            }
            if metadata.nlink() != 1 {
                if attempt == 0 {
                    drop(file);
                    let _ = remove_matching_temp_links(path);
                    attempt = 1;
                    continue;
                }
                if attempt < 99 {
                    attempt += 1;
                    drop(file);
                    std::thread::sleep(std::time::Duration::from_millis(1));
                    continue;
                }
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "state file must be a real single-link file",
                ));
            }
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
            return Ok(());
        }
    }
    #[cfg(not(unix))]
    {
        Ok(())
    }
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

/// Provisions the deterministic synthetic store after [`prepare`] establishes
/// safe mode roots. Live mode is never initialized implicitly.
pub async fn provision_selected_store(config: &AppConfig) -> io::Result<()> {
    if config.mode != Mode::Synthetic {
        return Ok(());
    }
    let store = config.store_path();
    terminalq_store::provision::provision_night_wire_store(&store)
        .await
        .map_err(|error| io::Error::other(format!("cannot provision synthetic store: {error}")))
}

/// Prepares isolated synthetic and live directories and default configuration.
///
/// Repeating setup never overwrites configuration or application data.
pub fn prepare(config: &AppConfig) -> io::Result<SetupReport> {
    let preexisting = config.home.exists();
    create_private_dir(&config.home)?;
    tighten_dir_permissions(&config.home)?;
    // Setup provisions both roots. Preflight both before creating either one.
    // Startup rechecks the selected mode under the store lock.
    for mode in [Mode::Synthetic, Mode::Live] {
        account_path(&AppConfig::new(&config.home, mode))?;
    }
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
        let _store_lock = terminalq_store::provision::lock_store_path(&store)?;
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

// This record must survive loss of the entire enrolled mode directory.
fn account_requirement(config: &AppConfig) -> std::path::PathBuf {
    config
        .home
        .join(format!("{}.accounts-required", config.mode.as_str()))
}

/// Only an unenrolled workspace may use launcher sign-in.
pub(crate) fn account_path(config: &AppConfig) -> io::Result<Option<std::path::PathBuf>> {
    let root = config.active_root();
    reject_unsafe_dir(root)?;
    let db = root.join("accounts.sqlite3");
    let marker = root.join("accounts.enabled");
    let required = account_requirement(config);
    for path in [&db, &marker, &required] {
        reject_unsafe_file(path)?;
    }
    for suffix in ["-journal", "-shm", "-wal"] {
        reject_unsafe_file(&root.join(format!("accounts.sqlite3{suffix}")))?;
    }
    match (db.try_exists()?, marker.try_exists()?) {
        (false, false) if !required.try_exists()? => Ok(None),
        (true, true) => {
            tighten_file_permissions(&db)?;
            // Adopt complete directories from earlier builds, including restores.
            create_if_absent(&required, "1\n")?;
            Ok(Some(db))
        }
        _ => Err(io::Error::other(format!(
            "Account files are incomplete for {} mode. Restore the private directory before starting.",
            config.mode.as_str()
        ))),
    }
}

/// Initial ownership is a terminal operation. No browser can claim an unconfigured workspace.
pub async fn enroll_owner(config: &AppConfig) -> io::Result<()> {
    use std::io::IsTerminal;
    let _ownership = terminalq_store::startup::acquire_local_ownership(&config.store_path())
        .map_err(io::Error::other)?;
    if account_path(config)?.is_some() {
        return Err(io::Error::other(
            "An owner already exists. Sign in to manage accounts.",
        ));
    }
    if !io::stdin().is_terminal() {
        return Err(io::Error::other("Run owner setup in a local terminal."));
    }
    let mut username = String::new();
    let mut display_name = String::new();
    eprint!("Owner username (3–32 characters): ");
    io::stdin().read_line(&mut username)?;
    eprint!("Display name (Enter to use your username): ");
    io::stdin().read_line(&mut display_name)?;
    let name = if display_name.trim().is_empty() {
        username.trim()
    } else {
        display_name.trim()
    };
    let password = rpassword::prompt_password("Password (15–128 characters): ")?;
    if rpassword::prompt_password("Confirm password: ")? != password {
        return Err(io::Error::other("The two entries did not match."));
    }
    let db = config.active_root().join("accounts.sqlite3");
    if !create_if_absent(&db, "")? {
        return Err(io::Error::other("An account directory already exists."));
    }
    if let Err(error) =
        terminalq_api::accounts::Accounts::enroll(&db, username.trim(), name, password).await
    {
        fs::remove_file(db)?;
        return Err(io::Error::other(error));
    }
    create_if_absent(&account_requirement(config), "1\n")?;
    create_if_absent(&config.active_root().join("accounts.enabled"), "1\n")?;
    println!("Owner created. Start the workspace and sign in with your username.");
    Ok(())
}

/// The operator must select an existing private home. Never enroll, repair,
/// restore or create a workspace as a side effect of this command.
pub(crate) async fn rename_owner(config: &AppConfig) -> Result<(), &'static str> {
    use std::io::IsTerminal;

    const TERMINAL: &str = "Run the owner rename in a local terminal.";
    if !io::stdin().is_terminal() || !io::stderr().is_terminal() {
        return Err(TERMINAL);
    }
    let read = |prompt: &str| -> Result<String, &'static str> {
        eprint!("{prompt}");
        let mut input = String::new();
        io::stdin().read_line(&mut input).map_err(|_| TERMINAL)?;
        Ok(input.trim_end_matches(['\n', '\r']).to_owned())
    };
    eprintln!(
        "The owner keeps the same workspace, password and passkeys. The old username will be retired permanently."
    );
    let current = read("Current owner username: ")?;
    let next = read("New username: ")?;
    let name = read("New display name: ")?;
    let password = rpassword::prompt_password("Current owner password: ").map_err(|_| TERMINAL)?;
    if read("Type RENAME to confirm: ")? != "RENAME" {
        return Err("Rename canceled.");
    }
    if !config.modes_are_physically_isolated() || !config.state_paths_are_safe() {
        return Err(
            "Check the private workspace directories and permissions before renaming the owner.",
        );
    }
    terminalq_api::accounts::Accounts::rename_owner(config, &current, &next, &name, password).await
}
