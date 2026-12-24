use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

fn scratch_home(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let mut path = std::env::temp_dir();
    path.push(format!("tq-cli-{label}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&path).expect("scratch home");
    path
}

fn run_tq(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_tq"))
        .args(args)
        .env_remove("TERMINALQ_MODE")
        .env_remove("TERMINALQ_HOME")
        .env_remove("TERMINALQ_PORT")
        .env_remove("TERMINALQ_LIVE_OPT_IN")
        .env_remove("TERMINALQ_LIVE_ENDPOINT")
        .output()
        .expect("run tq")
}

#[test]
fn setup_is_repeatable_preserves_data_and_diagnose_reports_safe_readiness() {
    let home = scratch_home("setup");
    let home_arg = home.to_string_lossy().to_string();
    let before = run_tq(&["diagnose", "--home", &home_arg, "--mode", "synthetic"]);
    assert!(before.status.success(), "diagnose runs before setup");
    let before_text = String::from_utf8_lossy(&before.stdout);
    assert!(before_text.contains("startup_stage: unconfigured"));
    assert!(before_text.contains("application_version: 0.1.0"));
    assert!(before_text.contains("schema_version: 1"));
    assert!(before_text.contains("mode: synthetic"));
    assert!(before_text.contains("remediation: Run `tq setup`"));

    let first = run_tq(&["setup", "--home", &home_arg, "--mode", "synthetic"]);
    assert!(first.status.success(), "setup succeeds");
    let first_text = String::from_utf8_lossy(&first.stdout);
    assert!(first_text.contains("setup complete: mode=synthetic"));
    assert!(first_text.contains("config_created=true"));

    let private_file = home
        .join("synthetic")
        .join("data")
        .join("private-briefing.txt");
    std::fs::write(&private_file, "SECRET-PRIVATE-MARKER").expect("write private data");
    let second = run_tq(&["setup", "--home", &home_arg, "--mode", "synthetic"]);
    assert!(second.status.success(), "repeat setup succeeds");
    let second_text = String::from_utf8_lossy(&second.stdout);
    assert!(second_text.contains("config_created=false"));
    assert!(second_text.contains("existing_state_preserved=true"));
    assert_eq!(
        std::fs::read_to_string(&private_file).expect("read preserved data"),
        "SECRET-PRIVATE-MARKER"
    );

    let after = run_tq(&["diagnose", "--home", &home_arg, "--mode", "synthetic"]);
    assert!(after.status.success());
    let after_text = String::from_utf8_lossy(&after.stdout);
    assert!(after_text.contains("startup_stage: prepared"));
    assert!(after_text.contains("application_version: 0.1.0"));
    assert!(after_text.contains("schema_version: 1"));
    assert!(after_text.contains("mode: synthetic"));
    assert!(after_text.contains("remediation: none"));
    assert!(!after_text.contains("SECRET-PRIVATE-MARKER"));

    let live = run_tq(&["diagnose", "--home", &home_arg, "--mode", "live"]);
    assert!(live.status.success());
    let live_text = String::from_utf8_lossy(&live.stdout);
    assert!(live_text.contains("mode: live"));
    assert!(live_text.contains("startup_stage: unconfigured"));
    assert!(live_text.contains("Live mode is unconfigured"));
    assert!(live_text.contains("--mode synthetic"));
    assert!(!live_text.contains("SECRET-PRIVATE-MARKER"));

    let invalid = run_tq(&["diagnose", "--home", &home_arg, "--mode", "bogus"]);
    assert!(!invalid.status.success());
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("unsupported mode"));
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn start_serves_loopback_chrome_and_health_and_reports_readiness() {
    let home = scratch_home("start");
    let home_arg = home.to_string_lossy().to_string();
    let mut child = Command::new(env!("CARGO_BIN_EXE_tq"))
        .args([
            "start",
            "--home",
            &home_arg,
            "--mode",
            "synthetic",
            "--port",
            "0",
        ])
        .env_remove("TERMINALQ_MODE")
        .env_remove("TERMINALQ_HOME")
        .env_remove("TERMINALQ_PORT")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn tq start");
    let stdout = child.stdout.take().expect("stdout pipe");
    let mut reader = BufReader::new(stdout);
    let mut ready_line = String::new();
    reader.read_line(&mut ready_line).expect("read readiness");
    assert!(
        ready_line.starts_with("TerminalQ ready: http://127.0.0.1:"),
        "ready line: {ready_line}"
    );
    assert!(ready_line.contains("mode=synthetic"));
    let url = ready_line
        .trim()
        .split_whitespace()
        .find(|part| part.starts_with("http://127.0.0.1:"))
        .expect("ready URL");
    let address = url.strip_prefix("http://").expect("http URL");

    let mut stream = TcpStream::connect(address).expect("connect tq start");
    stream
        .write_all(b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
        .expect("write chrome request");
    let mut chrome = String::new();
    stream.read_to_string(&mut chrome).expect("read chrome");
    assert!(chrome.starts_with("HTTP/1.1 200"));
    assert!(chrome.contains("TerminalQ"));
    assert!(chrome.contains("data-mode=\"synthetic\""));

    let mut stream = TcpStream::connect(address).expect("connect health");
    stream
        .write_all(b"GET /api/v1/health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
        .expect("write health request");
    let mut health = String::new();
    stream.read_to_string(&mut health).expect("read health");
    assert!(health.starts_with("HTTP/1.1 200"));
    assert!(health.contains("\"status\":\"ready\""));
    assert!(health.contains("\"mode\":\"synthetic\""));
    assert!(health.contains("\"schema_version\":1"));
    assert!(
        health
            .to_ascii_lowercase()
            .contains("cache-control: no-store")
    );

    let _ = child.kill();
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&home);
}
