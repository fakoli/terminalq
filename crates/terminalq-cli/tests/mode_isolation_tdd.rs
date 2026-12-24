use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use terminalq_api::config::{AppConfig, Mode};

static SCRATCH_SEQUENCE: AtomicUsize = AtomicUsize::new(0);

fn scratch_home(label: &str) -> std::path::PathBuf {
    let sequence = SCRATCH_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let mut path = std::env::temp_dir();
    path.push(format!("tq-mode-{label}-{}-{sequence}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    path
}

fn command(args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tq"));
    command
        .args(args)
        .env_remove("TERMINALQ_HOME")
        .env_remove("TERMINALQ_MODE")
        .env_remove("TERMINALQ_PORT")
        .env_remove("TERMINALQ_LIVE_OPT_IN")
        .env_remove("TERMINALQ_LIVE_ENDPOINT");
    command
}

fn run_tq(args: &[&str]) -> Output {
    command(args).output().expect("run tq")
}

#[cfg(unix)]
fn make_private_file(path: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .expect("private file mode");
}

#[cfg(not(unix))]
fn make_private_file(_: &std::path::Path) {}

#[test]
fn default_and_explicit_modes_use_distinct_state_roots() {
    let home = scratch_home("roots");
    let home_arg = home.to_string_lossy().into_owned();

    let setup = run_tq(&["setup", "--home", &home_arg]);
    assert!(
        setup.status.success(),
        "default setup failed: {}",
        String::from_utf8_lossy(&setup.stderr)
    );
    assert!(String::from_utf8_lossy(&setup.stdout).contains("mode=synthetic"));

    let synthetic = AppConfig::new(&home, Mode::Synthetic);
    let live = AppConfig::new(&home, Mode::Live);
    assert_eq!(synthetic.active_root(), home.join("synthetic"));
    assert_eq!(live.active_root(), home.join("live"));
    assert_ne!(synthetic.store_path(), live.store_path());
    assert_ne!(synthetic.cache_dir(), live.cache_dir());
    assert_ne!(synthetic.runtime_dir(), live.runtime_dir());
    assert_ne!(synthetic.config_path, live.config_path);
    assert_eq!(
        std::fs::read_to_string(&synthetic.config_path).expect("synthetic config"),
        "mode = \"synthetic\"\n"
    );
    assert_eq!(
        std::fs::read_to_string(&live.config_path).expect("live config"),
        "mode = \"live\"\n"
    );

    let synthetic_store = synthetic.store_path();
    let synthetic_cache_marker = synthetic.cache_dir().join("synthetic-only.cache");
    std::fs::write(&synthetic_store, "SYNTHETIC-STORE-ONLY").expect("synthetic store");
    std::fs::write(&synthetic_cache_marker, "SYNTHETIC-CACHE-ONLY")
        .expect("synthetic cache marker");
    make_private_file(&synthetic_store);
    make_private_file(&synthetic_cache_marker);

    let live_setup = run_tq(&["setup", "--home", &home_arg, "--mode", "live"]);
    assert!(
        live_setup.status.success(),
        "live setup failed: {}",
        String::from_utf8_lossy(&live_setup.stderr)
    );
    assert!(String::from_utf8_lossy(&live_setup.stdout).contains("mode=live"));
    assert_eq!(
        std::fs::read_to_string(&synthetic_store).expect("preserved synthetic store"),
        "SYNTHETIC-STORE-ONLY"
    );
    assert_eq!(
        std::fs::read_to_string(&synthetic_cache_marker).expect("preserved synthetic cache"),
        "SYNTHETIC-CACHE-ONLY"
    );
    assert!(
        !live.store_path().exists(),
        "live setup must not copy the store"
    );
    assert!(
        !live.cache_dir().join("synthetic-only.cache").exists(),
        "live setup must not copy the cache"
    );

    let default_diagnose = run_tq(&["diagnose", "--home", &home_arg, "--port", "0"]);
    assert!(default_diagnose.status.success());
    let default_text = String::from_utf8_lossy(&default_diagnose.stdout);
    assert!(default_text.contains("startup_stage: prepared"));
    assert!(default_text.contains("mode: synthetic"));

    let live_diagnose = run_tq(&[
        "diagnose", "--home", &home_arg, "--mode", "live", "--port", "0",
    ]);
    assert!(live_diagnose.status.success());
    let live_text = String::from_utf8_lossy(&live_diagnose.stdout);
    assert!(live_text.contains("startup_stage: unconfigured"));
    assert!(live_text.contains("mode: live"));
    assert!(live_text.contains("Live mode is unconfigured"));
    assert!(!live_text.contains("SYNTHETIC-STORE-ONLY"));
    assert!(!live_text.contains("SYNTHETIC-CACHE-ONLY"));

    let _ = std::fs::remove_dir_all(home);
}

#[test]
fn invalid_mode_state_fails_closed_and_explicit_mode_wins() {
    let home = scratch_home("invalid");
    let home_arg = home.to_string_lossy().into_owned();
    let setup = run_tq(&["setup", "--home", &home_arg]);
    assert!(setup.status.success());

    for invalid in ["bogus", "", "   "] {
        let output = command(&["diagnose", "--home", &home_arg, "--port", "0"])
            .env("TERMINALQ_MODE", invalid)
            .output()
            .expect("run invalid environment mode");
        assert!(
            !output.status.success(),
            "invalid TERMINALQ_MODE {invalid:?} must fail closed"
        );
        assert!(String::from_utf8_lossy(&output.stderr).contains("unsupported mode"));
    }

    let explicit = command(&[
        "diagnose",
        "--home",
        &home_arg,
        "--mode",
        "synthetic",
        "--port",
        "0",
    ])
    .env("TERMINALQ_MODE", "bogus")
    .output()
    .expect("run explicit mode override");
    assert!(
        explicit.status.success(),
        "explicit valid mode should override invalid environment: {}",
        String::from_utf8_lossy(&explicit.stderr)
    );
    let explicit_text = String::from_utf8_lossy(&explicit.stdout);
    assert!(explicit_text.contains("startup_stage: prepared"));
    assert!(explicit_text.contains("mode: synthetic"));

    let _ = std::fs::remove_dir_all(home);
}

#[test]
fn selected_mode_config_drift_is_unconfigured_without_cross_mode_fallback() {
    let home = scratch_home("drift");
    let home_arg = home.to_string_lossy().into_owned();
    let setup = run_tq(&["setup", "--home", &home_arg]);
    assert!(setup.status.success());

    let live = AppConfig::new(&home, Mode::Live);
    std::fs::write(&live.config_path, "mode = \"synthetic\"\n").expect("write drifted live config");
    make_private_file(&live.config_path);

    let diagnose = run_tq(&[
        "diagnose", "--home", &home_arg, "--mode", "live", "--port", "0",
    ]);
    assert!(diagnose.status.success());
    let text = String::from_utf8_lossy(&diagnose.stdout);
    assert!(text.contains("startup_stage: unconfigured"));
    assert!(text.contains("mode: live"));
    assert!(text.contains("Configuration drift"));

    let _ = std::fs::remove_dir_all(home);
}
