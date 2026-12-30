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

struct ChildGuard(std::process::Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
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

const INITIAL_MIGRATION: &str = include_str!("../../terminalq-store/migrations/0001_initial.sql");

fn remove_store_sidecars(path: &std::path::Path) {
    for suffix in ["-wal", "-shm"] {
        let sidecar = PathBuf::from(format!("{}{suffix}", path.display()));
        match std::fs::remove_file(&sidecar) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => panic!("remove stale SQLite sidecar {sidecar:?}: {error}"),
        }
    }
}

fn create_sqlite(path: &std::path::Path, sql: &str) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime");
    runtime.block_on(async {
        use sqlx::ConnectOptions;
        let options = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .foreign_keys(true)
            .disable_statement_logging();
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .expect("create test sqlite store");
        sqlx::raw_sql(sql)
            .execute(&pool)
            .await
            .expect("prepare test sqlite store");
        pool.close().await;
    });
}

fn http_request(address: &str, request: &str) -> String {
    let mut stream = TcpStream::connect(address).expect("connect tq server");
    stream
        .write_all(request.as_bytes())
        .expect("write HTTP request");
    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .expect("read HTTP response");
    response
}

fn header_values<'a>(response: &'a str, name: &str) -> Vec<&'a str> {
    response
        .split("\r\n")
        .skip(1)
        .take_while(|line| !line.is_empty())
        .filter_map(|line| {
            let (header_name, value) = line.split_once(':')?;
            header_name
                .eq_ignore_ascii_case(name)
                .then_some(value.trim())
        })
        .collect()
}

#[cfg(target_os = "linux")]
fn process_has_child(parent: u32, child: u32) -> bool {
    let tasks = match std::fs::read_dir(format!("/proc/{parent}/task")) {
        Ok(tasks) => tasks,
        Err(_) => return false,
    };
    tasks.filter_map(Result::ok).any(|task| {
        std::fs::read_to_string(task.path().join("children"))
            .map(|children| {
                children
                    .split_whitespace()
                    .any(|pid| pid.parse::<u32>() == Ok(child))
            })
            .unwrap_or(false)
    })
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
    assert!(before_text.contains(&format!(
        "schema_version: {}",
        terminalq_store::STORE_SCHEMA_VERSION
    )));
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

    let after = run_tq(&[
        "diagnose",
        "--home",
        &home_arg,
        "--mode",
        "synthetic",
        "--port",
        "0",
    ]);
    assert!(after.status.success());
    let after_text = String::from_utf8_lossy(&after.stdout);
    assert!(after_text.contains("startup_stage: prepared"));
    assert!(after_text.contains("application_version: 0.1.0"));
    assert!(after_text.contains(&format!(
        "schema_version: {}",
        terminalq_store::STORE_SCHEMA_VERSION
    )));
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

#[cfg(unix)]
fn install_capture_browser(home: &std::path::Path) -> (PathBuf, PathBuf) {
    use std::os::unix::fs::PermissionsExt;

    let browser_capture = home.join("browser-handoff-path");
    let browser_launcher = home.join("fake-browser");
    // The polling reader treats file existence as readiness. Publish both lines together.
    std::fs::write(
        &browser_launcher,
        r#"#!/bin/sh
set -eu
umask 077
capture_tmp="$TERMINALQ_BROWSER_CAPTURE.tmp.$$"
printf '%s\n%s\n' "$1" "$$" > "$capture_tmp"
exec mv "$capture_tmp" "$TERMINALQ_BROWSER_CAPTURE"
"#,
    )
    .expect("write fake browser launcher");
    std::fs::set_permissions(&browser_launcher, std::fs::Permissions::from_mode(0o700))
        .expect("make fake browser executable");
    (browser_launcher, browser_capture)
}

#[cfg(unix)]
#[test]
fn start_serves_loopback_chrome_and_health_and_reports_readiness() {
    use std::os::unix::fs::PermissionsExt;

    let home = scratch_home("start");
    let home_arg = home.to_string_lossy().to_string();
    let (browser_launcher, browser_capture) = install_capture_browser(&home);

    let mut child_process = Command::new(env!("CARGO_BIN_EXE_tq"))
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
        .env("TERMINALQ_BROWSER", &browser_launcher)
        .env("TERMINALQ_BROWSER_CAPTURE", &browser_capture)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn tq start");
    let stdout = child_process.stdout.take().expect("stdout pipe");
    let mut stderr = child_process.stderr.take().expect("stderr pipe");
    let mut child_guard = ChildGuard(child_process);
    let mut reader = BufReader::new(stdout);
    let mut ready_line = String::new();
    reader.read_line(&mut ready_line).expect("read readiness");
    assert!(ready_line.starts_with("TerminalQ ready: http://127.0.0.1:"));
    assert!(ready_line.contains("mode=synthetic"));
    let url = ready_line
        .split_whitespace()
        .find(|part| part.starts_with("http://127.0.0.1:"))
        .expect("ready URL");
    let address = url.strip_prefix("http://").expect("http URL");

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while !browser_capture.is_file() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let browser_capture_text = std::fs::read_to_string(&browser_capture)
        .expect("launcher records private handoff path and process id");
    let mut browser_capture_lines = browser_capture_text.lines();
    let handoff_path = PathBuf::from(
        browser_capture_lines
            .next()
            .expect("launcher receives private handoff path"),
    );
    let browser_launcher_pid = browser_capture_lines
        .next()
        .expect("launcher records its process id")
        .parse::<u32>()
        .expect("launcher process id is numeric");
    assert!(
        browser_capture_lines.next().is_none(),
        "launcher capture contains only path and process id"
    );
    #[cfg(target_os = "linux")]
    {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while process_has_child(child_guard.0.id(), browser_launcher_pid)
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            !process_has_child(child_guard.0.id(), browser_launcher_pid),
            "short-lived browser launcher child was not reaped"
        );
    }
    assert_eq!(
        handoff_path.parent(),
        Some(home.join("synthetic/runtime").as_path())
    );
    assert_eq!(
        std::fs::symlink_metadata(&handoff_path)
            .expect("private handoff metadata")
            .permissions()
            .mode()
            & 0o777,
        0o600
    );

    let chrome = http_request(
        address,
        &format!("GET / HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"),
    );
    assert!(chrome.starts_with("HTTP/1.1 200"));
    assert!(chrome.contains("src=\"/assets/app.js\""));
    assert!(chrome.contains("terminalq-bootstrap-ready"));
    assert!(!chrome.contains("Local browser application scaffold."));
    assert!(header_values(&chrome, "set-cookie").is_empty());
    assert!(!chrome.contains("tq_bootstrap"));

    let browser_bundle = http_request(
        address,
        &format!("GET /assets/app.js HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"),
    );
    assert!(
        browser_bundle.starts_with("HTTP/1.1 200"),
        "{browser_bundle}"
    );
    assert!(
        browser_bundle
            .to_ascii_lowercase()
            .contains("content-type: application/javascript")
    );
    assert!(browser_bundle.contains("/api/v1/preferences"));
    assert!(browser_bundle.contains("Saved briefing"));

    let handoff = std::fs::read_to_string(&handoff_path).expect("read private browser handoff");
    let bootstrap_secret = handoff
        .split_once("let bootstrapSecret=\"")
        .and_then(|(_, tail)| tail.split_once('"'))
        .map(|(secret, _)| secret)
        .expect("handoff contains one-time secret");
    assert_eq!(bootstrap_secret.len(), 64);
    assert!(
        bootstrap_secret
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    );
    assert!(handoff.contains(&format!("const applicationOrigin=\"http://{address}\"")));
    assert!(!ready_line.contains(bootstrap_secret));
    assert!(!browser_capture.to_string_lossy().contains(bootstrap_secret));
    assert!(!handoff_path.to_string_lossy().contains(bootstrap_secret));

    let undocumented_cookie_attempt = http_request(
        address,
        &format!(
            "POST /api/v1/session/bootstrap HTTP/1.1\r\nHost: {address}\r\nOrigin: http://{address}\r\nCookie: tq_bootstrap={bootstrap_secret}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        ),
    );
    assert!(
        undocumented_cookie_attempt.starts_with("HTTP/1.1 400"),
        "{undocumented_cookie_attempt}"
    );
    assert!(header_values(&undocumented_cookie_attempt, "set-cookie").is_empty());

    let body = format!(r#"{{"secret":"{bootstrap_secret}"}}"#);
    let bootstrap_request = format!(
        "POST /api/v1/session/bootstrap HTTP/1.1\r\nHost: {address}\r\nOrigin: http://{address}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let established = http_request(address, &bootstrap_request);
    assert!(established.starts_with("HTTP/1.1 200"), "{established}");
    let session_cookies = header_values(&established, "set-cookie");
    assert_eq!(session_cookies.len(), 1);
    let session_cookie = session_cookies[0]
        .strip_suffix("; HttpOnly; SameSite=Strict; Path=/api/v1")
        .expect("canonical authenticated session cookie");
    assert!(session_cookie.starts_with("tq_session="));
    assert!(!established.contains(bootstrap_secret));

    let reused = http_request(address, &bootstrap_request);
    assert!(reused.starts_with("HTTP/1.1 401"), "{reused}");
    assert!(!reused.contains(bootstrap_secret));
    assert!(header_values(&reused, "set-cookie").is_empty());

    let session = http_request(
        address,
        &format!(
            "GET /api/v1/session HTTP/1.1\r\nHost: {address}\r\nCookie: {session_cookie}\r\nConnection: close\r\n\r\n"
        ),
    );
    assert!(session.starts_with("HTTP/1.1 200"), "{session}");
    assert!(!session.contains(bootstrap_secret));
    assert!(!session.contains(session_cookie));

    let preferences = http_request(
        address,
        &format!(
            "GET /api/v1/preferences HTTP/1.1\r\nHost: {address}\r\nCookie: {session_cookie}\r\nConnection: close\r\n\r\n"
        ),
    );
    assert!(preferences.starts_with("HTTP/1.1 200"), "{preferences}");
    assert!(
        preferences
            .to_ascii_lowercase()
            .contains("content-type: application/json")
    );
    assert!(preferences.contains("\"principal_id\":\"prn_owner_human\""));
    assert!(preferences.contains("\"last_selected_status\":\"none\""));
    assert!(!preferences.contains("<!doctype html>"));

    let submission_body = format!(
        r#"{{"prompt":{:?},"idempotency_key":"fresh-start:0001","expected_revision":0}}"#,
        terminalq_runtime::submission::NIGHT_WIRE_STARTER_PROMPT
    );
    let submission = http_request(
        address,
        &format!(
            "POST /api/v1/rooms/room_night_wire/submissions HTTP/1.1\r\nHost: {address}\r\nOrigin: http://{address}\r\nContent-Type: application/json\r\nCookie: {session_cookie}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{submission_body}",
            submission_body.len()
        ),
    );
    assert!(submission.starts_with("HTTP/1.1 200"), "{submission}");
    assert!(submission.contains("\"room_id\":\"room_night_wire\""));
    assert!(submission.contains("\"status\":\"filed\""));

    let room_events = http_request(
        address,
        &format!(
            "GET /api/v1/rooms/room_night_wire/events HTTP/1.1\r\nHost: {address}\r\nCookie: {session_cookie}\r\nLast-Event-ID: 9223372036854775808\r\nConnection: close\r\n\r\n"
        ),
    );
    assert!(room_events.starts_with("HTTP/1.1 200"), "{room_events}");
    assert!(
        room_events
            .to_ascii_lowercase()
            .contains("content-type: text/event-stream")
    );
    assert!(room_events.contains("event: reset\n"), "{room_events}");
    assert!(
        room_events.contains("\"reason\":\"sequence_gap\""),
        "{room_events}"
    );
    assert!(!room_events.contains(bootstrap_secret));
    assert!(!room_events.contains(session_cookie));

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while handoff_path.exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(!handoff_path.exists(), "one-time handoff file is removed");

    let mut stream = TcpStream::connect(address).expect("connect health");
    stream
        .write_all(b"GET /api/v1/health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
        .expect("write health request");
    let mut health = String::new();
    stream.read_to_string(&mut health).expect("read health");
    assert!(health.starts_with("HTTP/1.1 200"));
    assert!(health.contains("\"status\":\"ok\""));
    assert!(health.contains("\"startup_stage\":\"ready\""));
    assert!(health.contains("\"mode\":\"synthetic\""));
    assert!(health.contains(&format!(
        "\"schema_version\":{}",
        terminalq_store::STORE_SCHEMA_VERSION
    )));
    assert!(!health.contains(bootstrap_secret));
    assert!(
        health
            .to_ascii_lowercase()
            .contains("cache-control: no-store")
    );

    child_guard.0.kill().expect("stop tq start");
    child_guard.0.wait().expect("wait for tq start");
    let mut stderr_text = String::new();
    stderr
        .read_to_string(&mut stderr_text)
        .expect("read tq stderr");
    assert!(!stderr_text.contains(bootstrap_secret));

    let _ = std::fs::remove_dir_all(&home);
}

#[cfg(unix)]
#[test]
fn second_tq_start_for_same_home_fails_before_browser_or_readiness() {
    use std::os::unix::fs::PermissionsExt;

    let home = scratch_home("exclusive-start");
    let home_arg = home.to_string_lossy().to_string();
    let browser_launcher = home.join("exclusive-start-browser");
    std::fs::write(&browser_launcher, "#!/bin/sh\nexit 0\n").expect("write fake browser launcher");
    std::fs::set_permissions(&browser_launcher, std::fs::Permissions::from_mode(0o700))
        .expect("make fake browser executable");

    let mut first = Command::new(env!("CARGO_BIN_EXE_tq"))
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
        .env("TERMINALQ_BROWSER", &browser_launcher)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn first tq start");
    let first_stdout = first.stdout.take().expect("first stdout");
    let mut first = ChildGuard(first);
    let mut first_reader = BufReader::new(first_stdout);
    let mut ready = String::new();
    first_reader
        .read_line(&mut ready)
        .expect("read first readiness");
    assert!(ready.starts_with("TerminalQ ready: http://127.0.0.1:"));
    let first_port = ready
        .split_once("http://127.0.0.1:")
        .and_then(|(_, tail)| tail.split_whitespace().next())
        .expect("first server port")
        .to_owned();

    let second_browser_marker = home.join("second-browser-launched");
    let second_browser = home.join("second-start-browser");
    std::fs::write(
        &second_browser,
        "#!/bin/sh\nprintf launched > \"$TERMINALQ_BROWSER_MARKER\"\n",
    )
    .expect("write second browser launcher");
    std::fs::set_permissions(&second_browser, std::fs::Permissions::from_mode(0o700))
        .expect("make second browser executable");
    let second = Command::new(env!("CARGO_BIN_EXE_tq"))
        .args([
            "start",
            "--home",
            &home_arg,
            "--mode",
            "synthetic",
            "--port",
            &first_port,
        ])
        .env_remove("TERMINALQ_MODE")
        .env_remove("TERMINALQ_HOME")
        .env_remove("TERMINALQ_PORT")
        .env("TERMINALQ_BROWSER", &second_browser)
        .env("TERMINALQ_BROWSER_MARKER", &second_browser_marker)
        .output()
        .expect("run second tq start");
    assert!(
        !second.status.success(),
        "second start unexpectedly succeeded"
    );
    assert!(
        !String::from_utf8_lossy(&second.stdout).contains("TerminalQ ready"),
        "second start reported false readiness"
    );
    assert!(
        String::from_utf8_lossy(&second.stderr)
            .contains("local store is already in use by another TerminalQ server"),
        "second start did not report exclusive ownership: {}",
        String::from_utf8_lossy(&second.stderr)
    );
    assert!(
        !second_browser_marker.exists(),
        "second start launched a browser without store ownership"
    );

    first.0.kill().expect("stop first tq start");
    first.0.wait().expect("wait for first tq start");
    let _ = std::fs::remove_dir_all(&home);
}

#[cfg(unix)]
#[test]
fn start_fails_before_browser_or_readiness_for_invalid_store_shapes() {
    use std::os::unix::fs::PermissionsExt;

    for shape in ["corrupt", "partial", "incompatible"] {
        let home = scratch_home(&format!("start-invalid-{shape}"));
        let home_arg = home.to_string_lossy().to_string();
        let setup = run_tq(&["setup", "--home", &home_arg, "--mode", "synthetic"]);
        assert!(setup.status.success(), "setup for {shape}");
        let store = home.join("synthetic/store.sqlite3");
        if shape != "corrupt" {
            std::fs::remove_file(&store).expect("replace provisioned store with invalid fixture");
        }
        remove_store_sidecars(&store);
        match shape {
            "corrupt" => {
                std::fs::write(&store, b"not a sqlite database").expect("write corrupt database")
            }
            "partial" => create_sqlite(
                &store,
                "PRAGMA user_version = 1; CREATE TABLE principals (id TEXT PRIMARY KEY);",
            ),
            "incompatible" => {
                create_sqlite(&store, INITIAL_MIGRATION);
                create_sqlite(&store, "PRAGMA user_version = 99;");
            }
            _ => unreachable!(),
        }
        std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o600))
            .expect("private store permissions");

        let browser_marker = home.join("browser-launched");
        let browser_launcher = home.join("invalid-store-browser");
        std::fs::write(
            &browser_launcher,
            "#!/bin/sh\nprintf launched > \"$TERMINALQ_BROWSER_MARKER\"\n",
        )
        .expect("write browser launcher");
        std::fs::set_permissions(&browser_launcher, std::fs::Permissions::from_mode(0o700))
            .expect("make browser launcher executable");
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
            .env("TERMINALQ_BROWSER", &browser_launcher)
            .env("TERMINALQ_BROWSER_MARKER", &browser_marker)
            .env_remove("TERMINALQ_MODE")
            .env_remove("TERMINALQ_PORT")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn invalid-store start");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        let exited = loop {
            if child
                .try_wait()
                .expect("poll invalid-store start")
                .is_some()
            {
                break true;
            }
            if std::time::Instant::now() >= deadline {
                child.kill().expect("stop falsely-ready server");
                break false;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        let output = child
            .wait_with_output()
            .expect("collect invalid-store start");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(exited, "{shape} store left tq start running: {stdout}");
        assert!(
            !output.status.success(),
            "{shape} store unexpectedly started"
        );
        assert!(!stdout.contains("status=ready"), "{shape}: {stdout}");
        assert!(!stdout.contains("TerminalQ ready"), "{shape}: {stdout}");
        assert!(
            stderr.contains("cannot initialize local store"),
            "{shape} startup error was not explicit: {stderr}"
        );
        assert!(
            !browser_marker.exists(),
            "{shape} store launched a browser before service initialization"
        );
        let _ = std::fs::remove_dir_all(&home);
    }
}

#[test]
fn explicit_mode_overrides_bad_env_help_lists_commands_and_setup_is_private() {
    let home = scratch_home("mode");
    let home_arg = home.to_string_lossy().to_string();
    let overridden = Command::new(env!("CARGO_BIN_EXE_tq"))
        .args([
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
        .expect("run diagnose with bad env and explicit mode");
    assert!(
        overridden.status.success(),
        "explicit mode overrides bad env"
    );
    let text = String::from_utf8_lossy(&overridden.stdout);
    assert!(text.contains("mode: synthetic"));
    assert!(!text.contains("bogus"));
    let bad_env_port = Command::new(env!("CARGO_BIN_EXE_tq"))
        .args([
            "diagnose",
            "--home",
            &home_arg,
            "--mode",
            "synthetic",
            "--port",
            "0",
        ])
        .env("TERMINALQ_PORT", "not-a-port")
        .output()
        .expect("run diagnose with bad port env");
    assert!(
        bad_env_port.status.success(),
        "diagnose ignores TERMINALQ_PORT when --port is explicit"
    );
    let invalid_env_port = Command::new(env!("CARGO_BIN_EXE_tq"))
        .args(["diagnose", "--home", &home_arg, "--mode", "synthetic"])
        .env("TERMINALQ_PORT", "not-a-port")
        .env_remove("TERMINALQ_MODE")
        .output()
        .expect("run diagnose with invalid env port");
    assert!(!invalid_env_port.status.success());
    assert!(
        String::from_utf8_lossy(&invalid_env_port.stderr).contains("invalid port"),
        "diagnose rejects malformed TERMINALQ_PORT like start"
    );
    let port_on_setup = run_tq(&["setup", "--home", &home_arg, "--port", "1234"]);
    assert!(!port_on_setup.status.success());
    assert!(String::from_utf8_lossy(&port_on_setup.stderr).contains("--port is only valid"));

    let help = run_tq(&["--help"]);
    assert!(help.status.success());
    let subcommand_help = run_tq(&["setup", "--help"]);
    assert!(subcommand_help.status.success());
    assert!(String::from_utf8_lossy(&subcommand_help.stdout).contains("Usage:"));
    let unknown_option = run_tq(&["setup", "--bogus"]);
    assert!(!unknown_option.status.success());
    assert!(String::from_utf8_lossy(&unknown_option.stderr).contains("unknown option"));
    let empty_home = run_tq(&["setup", "--home", ""]);
    assert!(!empty_home.status.success());
    assert!(String::from_utf8_lossy(&empty_home.stderr).contains("empty value for --home"));
    let help_text = String::from_utf8_lossy(&help.stdout);
    assert!(help_text.contains("Usage:"));
    assert!(help_text.contains("tq setup"));
    assert!(help_text.contains("tq start"));
    assert!(help_text.contains("tq diagnose"));
    assert!(help_text.contains("Defaults:"));
    assert!(help_text.contains("mode: synthetic"));
    assert!(help_text.contains("TERMINALQ_BROWSER"));

    let setup = run_tq(&["setup", "--home", &home_arg, "--mode", "synthetic"]);
    assert!(setup.status.success());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(
            home.join("synthetic").join("config.toml"),
            "mode = \"synthetic\"\n",
        )
        .expect("seed config");
        std::fs::set_permissions(
            home.join("synthetic").join("data"),
            std::fs::Permissions::from_mode(0o755),
        )
        .expect("make data permissive");
        std::fs::set_permissions(
            home.join("synthetic").join("config.toml"),
            std::fs::Permissions::from_mode(0o644),
        )
        .expect("make config permissive");
        let second_setup = run_tq(&["setup", "--home", &home_arg, "--mode", "synthetic"]);
        assert!(second_setup.status.success());
        let dir_mode = |path: &std::path::Path| {
            std::fs::metadata(path)
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777
        };
        assert_eq!(dir_mode(&home.join("synthetic").join("data")), 0o700);
        assert_eq!(dir_mode(&home.join("synthetic").join("cache")), 0o700);
        assert_eq!(dir_mode(&home.join("live").join("runtime")), 0o700);
        assert_eq!(
            std::fs::metadata(home.join("synthetic").join("config.toml"))
                .expect("config metadata")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(home.join("environment.json"))
                .expect("marker metadata")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn configured_live_mode_agrees_across_start_health_and_diagnose() {
    let home = scratch_home("live");
    let home_arg = home.to_string_lossy().to_string();
    let setup = run_tq(&["setup", "--home", &home_arg, "--mode", "live"]);
    assert!(setup.status.success());
    let unavailable = Command::new(env!("CARGO_BIN_EXE_tq"))
        .args([
            "diagnose", "--home", &home_arg, "--mode", "live", "--port", "0",
        ])
        .env("TERMINALQ_LIVE_OPT_IN", "1")
        .env("TERMINALQ_LIVE_ENDPOINT", "http://127.0.0.1:9/smoke")
        .env_remove("TERMINALQ_MODE")
        .output()
        .expect("diagnose unavailable live");
    assert!(unavailable.status.success());
    let unavailable_text = String::from_utf8_lossy(&unavailable.stdout);
    assert!(unavailable_text.contains("startup_stage: unconfigured"));
    assert!(unavailable_text.contains("Live endpoint is unavailable"));
    let live_listener = std::net::TcpListener::bind("127.0.0.1:0").expect("dummy live endpoint");
    let live_port = live_listener.local_addr().expect("dummy live addr").port();
    let endpoint_owned = format!("http://127.0.0.1:{live_port}/smoke");
    let endpoint = endpoint_owned.as_str();
    // TQ-130: non-"1" TERMINALQ_LIVE_OPT_IN values (such as "true") must be rejected identically
    // across CLI, health, live portfolio, and live smoke validators.
    let rejected_true = Command::new(env!("CARGO_BIN_EXE_tq"))
        .args([
            "diagnose", "--home", &home_arg, "--mode", "live", "--port", "0",
        ])
        .env("TERMINALQ_LIVE_OPT_IN", "true")
        .env("TERMINALQ_LIVE_ENDPOINT", endpoint)
        .env_remove("TERMINALQ_MODE")
        .output()
        .expect("diagnose non-1 opt-in");
    assert!(rejected_true.status.success());
    let rejected_true_text = String::from_utf8_lossy(&rejected_true.stdout);
    assert!(rejected_true_text.contains("startup_stage: unconfigured"));
    assert!(rejected_true_text.contains("Live mode is unconfigured"));

    let diagnose = Command::new(env!("CARGO_BIN_EXE_tq"))
        .args([
            "diagnose", "--home", &home_arg, "--mode", "live", "--port", "0",
        ])
        .env("TERMINALQ_LIVE_OPT_IN", "1")
        .env("TERMINALQ_LIVE_ENDPOINT", endpoint)
        .env_remove("TERMINALQ_MODE")
        .output()
        .expect("diagnose configured live");
    assert!(diagnose.status.success());
    let diagnose_text = String::from_utf8_lossy(&diagnose.stdout);
    assert!(diagnose_text.contains("startup_stage: prepared"));
    assert!(diagnose_text.contains("mode: live"));
    assert!(diagnose_text.contains("remediation: none"));
    assert!(!diagnose_text.contains(endpoint));

    let mut child_process = Command::new(env!("CARGO_BIN_EXE_tq"))
        .args([
            "start", "--home", &home_arg, "--mode", "live", "--port", "0",
        ])
        .env("TERMINALQ_LIVE_OPT_IN", "1")
        .env("TERMINALQ_LIVE_ENDPOINT", endpoint)
        .env("TERMINALQ_BROWSER", "true")
        .env_remove("TERMINALQ_MODE")
        .env_remove("TERMINALQ_PORT")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn tq start live");
    let stdout = child_process.stdout.take().expect("stdout pipe");
    let child = ChildGuard(child_process);
    let mut reader = BufReader::new(stdout);
    let mut ready_line = String::new();
    reader.read_line(&mut ready_line).expect("read readiness");
    assert!(ready_line.contains("mode=live"), "ready line: {ready_line}");
    let url = ready_line
        .split_whitespace()
        .find(|part| part.starts_with("http://127.0.0.1:"))
        .expect("ready URL");
    let address = url.strip_prefix("http://").expect("http URL");
    let mut stream = TcpStream::connect(address).expect("connect live health");
    stream
        .write_all(b"GET /api/v1/health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
        .expect("write health request");
    let mut health = String::new();
    stream.read_to_string(&mut health).expect("read health");
    assert!(health.contains("\"status\":\"ok\""));
    assert!(health.contains("\"startup_stage\":\"ready\""));
    assert!(health.contains("\"mode\":\"live\""));
    assert!(health.contains("\"store_configured\":true"));
    drop(child);
    let _ = std::fs::remove_dir_all(&home);
}

#[cfg(unix)]
#[test]
fn symlinked_state_roots_and_config_files_are_rejected_and_not_ready() {
    use std::os::unix::fs::symlink;
    let home = scratch_home("symlink");
    let home_arg = home.to_string_lossy().to_string();
    let synthetic_root = home.join("synthetic");
    let live_root = home.join("live");
    std::fs::create_dir_all(&synthetic_root).expect("synthetic dir");
    std::fs::write(synthetic_root.join("config.toml"), "mode = \"synthetic\"\n")
        .expect("synthetic config");
    symlink(&synthetic_root, &live_root).expect("symlink live root to synthetic root");
    let diagnose = Command::new(env!("CARGO_BIN_EXE_tq"))
        .args([
            "diagnose", "--home", &home_arg, "--mode", "live", "--port", "0",
        ])
        .env("TERMINALQ_LIVE_OPT_IN", "1")
        .env("TERMINALQ_LIVE_ENDPOINT", "http://127.0.0.1:9/smoke")
        .env_remove("TERMINALQ_MODE")
        .output()
        .expect("diagnose symlinked roots");
    assert!(diagnose.status.success());
    let text = String::from_utf8_lossy(&diagnose.stdout);
    assert!(text.contains("startup_stage: unconfigured"));
    assert!(
        text.contains("Run `tq setup`") || text.contains("Remove symlinked or unsafe state paths")
    );
    let setup = run_tq(&["setup", "--home", &home_arg, "--mode", "synthetic"]);
    assert!(!setup.status.success());
    assert!(String::from_utf8_lossy(&setup.stderr).contains("real directory"));
    std::fs::remove_file(&live_root).expect("remove live symlink");

    let outside_root = scratch_home("outside-live");
    std::fs::write(outside_root.join("config.toml"), "mode = \"live\"\n").expect("outside config");
    symlink(&outside_root, &live_root).expect("symlink live to distinct outside root");
    let distinct_diagnose = Command::new(env!("CARGO_BIN_EXE_tq"))
        .args([
            "diagnose", "--home", &home_arg, "--mode", "live", "--port", "0",
        ])
        .env("TERMINALQ_LIVE_OPT_IN", "1")
        .env("TERMINALQ_LIVE_ENDPOINT", "http://127.0.0.1:9/smoke")
        .env_remove("TERMINALQ_MODE")
        .output()
        .expect("diagnose distinct symlinked root");
    assert!(distinct_diagnose.status.success());
    let distinct_text = String::from_utf8_lossy(&distinct_diagnose.stdout);
    assert!(distinct_text.contains("startup_stage: unconfigured"));
    assert!(!distinct_text.contains("remediation: none"));
    std::fs::remove_file(&live_root).expect("remove distinct live symlink");
    let _ = std::fs::remove_dir_all(&outside_root);

    let target_home = scratch_home("symlink-target");
    let target_file = target_home.join("outside-config.toml");
    std::fs::write(&target_file, "outside\n").expect("outside config");
    std::fs::create_dir_all(&live_root).expect("real live dir");
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&target_file, std::fs::Permissions::from_mode(0o644))
        .expect("set outside mode");
    let config_link = synthetic_root.join("config.toml");
    std::fs::remove_file(&config_link).expect("remove config");
    symlink(&target_file, &config_link).expect("symlink config");
    let config_diagnose = Command::new(env!("CARGO_BIN_EXE_tq"))
        .args([
            "diagnose",
            "--home",
            &home_arg,
            "--mode",
            "synthetic",
            "--port",
            "0",
        ])
        .env_remove("TERMINALQ_MODE")
        .env_remove("TERMINALQ_PORT")
        .output()
        .expect("diagnose symlinked config");
    assert!(config_diagnose.status.success());
    let config_text = String::from_utf8_lossy(&config_diagnose.stdout);
    assert!(config_text.contains("startup_stage: unconfigured"));
    assert!(!config_text.contains("remediation: none"));
    assert!(
        config_text.contains("Run `tq setup`")
            || config_text.contains("symlinked or unsafe state paths")
    );
    let setup_link = run_tq(&["setup", "--home", &home_arg, "--mode", "synthetic"]);
    assert!(!setup_link.status.success());
    assert!(String::from_utf8_lossy(&setup_link.stderr).contains("real file"));
    assert_eq!(
        std::fs::metadata(&target_file)
            .expect("outside metadata")
            .permissions()
            .mode()
            & 0o777,
        0o644
    );
    assert_eq!(
        std::fs::read_to_string(&target_file).expect("outside content"),
        "outside\n"
    );
    std::fs::remove_file(&config_link).expect("remove config symlink");
    std::fs::hard_link(&target_file, &config_link).expect("hard link config");
    let hard_link_setup = run_tq(&["setup", "--home", &home_arg, "--mode", "synthetic"]);
    assert!(!hard_link_setup.status.success());
    assert!(String::from_utf8_lossy(&hard_link_setup.stderr).contains("hard-linked"));
    assert_eq!(
        std::fs::metadata(&target_file)
            .expect("outside metadata")
            .permissions()
            .mode()
            & 0o777,
        0o644
    );
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&target_home);
}

#[cfg(unix)]
#[test]
fn symlinked_managed_leaf_makes_diagnose_unconfigured() {
    use std::os::unix::fs::symlink;
    let home = scratch_home("leaf-symlink");
    let home_arg = home.to_string_lossy().to_string();
    let setup = run_tq(&["setup", "--home", &home_arg, "--mode", "synthetic"]);
    assert!(setup.status.success());
    let cache = home.join("synthetic").join("cache");
    let outside = scratch_home("leaf-outside");
    std::fs::remove_dir_all(&cache).expect("remove cache dir");
    symlink(&outside, &cache).expect("symlink managed cache leaf");
    let diagnose = Command::new(env!("CARGO_BIN_EXE_tq"))
        .args([
            "diagnose",
            "--home",
            &home_arg,
            "--mode",
            "synthetic",
            "--port",
            "0",
        ])
        .env_remove("TERMINALQ_MODE")
        .env_remove("TERMINALQ_PORT")
        .output()
        .expect("diagnose leaf symlink");
    assert!(diagnose.status.success());
    let text = String::from_utf8_lossy(&diagnose.stdout);
    assert!(text.contains("startup_stage: unconfigured"));
    assert!(!text.contains("remediation: none"));
    let second_setup = run_tq(&["setup", "--home", &home_arg, "--mode", "synthetic"]);
    assert!(!second_setup.status.success());
    assert!(String::from_utf8_lossy(&second_setup.stderr).contains("real directory"));
    std::fs::remove_file(&cache).expect("remove cache symlink");
    std::fs::create_dir_all(&cache).expect("restore cache dir");
    let live_config = home.join("live").join("config.toml");
    let outside_config = outside.join("outside-live-config.toml");
    std::fs::write(&outside_config, "mode = \"live\"\n").expect("outside live config");
    std::fs::remove_file(&live_config).expect("remove live config");
    symlink(&outside_config, &live_config).expect("symlink inactive live config");
    let inactive_diagnose = Command::new(env!("CARGO_BIN_EXE_tq"))
        .args([
            "diagnose",
            "--home",
            &home_arg,
            "--mode",
            "synthetic",
            "--port",
            "0",
        ])
        .env_remove("TERMINALQ_MODE")
        .env_remove("TERMINALQ_PORT")
        .output()
        .expect("diagnose inactive config symlink");
    assert!(inactive_diagnose.status.success());
    let inactive_text = String::from_utf8_lossy(&inactive_diagnose.stdout);
    assert!(inactive_text.contains("startup_stage: unconfigured"));
    assert!(!inactive_text.contains("remediation: none"));
    let third_setup = run_tq(&["setup", "--home", &home_arg, "--mode", "synthetic"]);
    assert!(!third_setup.status.success());
    assert!(String::from_utf8_lossy(&third_setup.stderr).contains("real file"));
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&outside);
}

#[cfg(unix)]
#[test]
fn symlinked_store_path_makes_diagnose_unconfigured() {
    use std::os::unix::fs::symlink;
    let home = scratch_home("store-symlink");
    let home_arg = home.to_string_lossy().to_string();
    let setup = run_tq(&["setup", "--home", &home_arg, "--mode", "synthetic"]);
    assert!(setup.status.success());
    let outside = scratch_home("store-outside");
    let outside_store = outside.join("outside.sqlite3");
    std::fs::write(&outside_store, "not-a-db").expect("outside store");
    let store = home.join("synthetic").join("store.sqlite3");
    std::fs::remove_file(&store).expect("remove provisioned store");
    symlink(&outside_store, &store).expect("symlink store");
    let diagnose = Command::new(env!("CARGO_BIN_EXE_tq"))
        .args([
            "diagnose",
            "--home",
            &home_arg,
            "--mode",
            "synthetic",
            "--port",
            "0",
        ])
        .env_remove("TERMINALQ_MODE")
        .env_remove("TERMINALQ_PORT")
        .output()
        .expect("diagnose store symlink");
    assert!(diagnose.status.success());
    let text = String::from_utf8_lossy(&diagnose.stdout);
    assert!(text.contains("startup_stage: unconfigured"));
    assert!(!text.contains("remediation: none"));
    let second_setup = run_tq(&["setup", "--home", &home_arg, "--mode", "synthetic"]);
    assert!(!second_setup.status.success());
    assert!(String::from_utf8_lossy(&second_setup.stderr).contains("store"));
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&outside);
}

#[cfg(unix)]
#[test]
fn missing_and_permission_drifted_state_get_actionable_remediation() {
    use std::os::unix::fs::PermissionsExt;
    let home = scratch_home("layout-drift");
    let home_arg = home.to_string_lossy().to_string();
    let setup = run_tq(&["setup", "--home", &home_arg, "--mode", "synthetic"]);
    assert!(setup.status.success());
    let cache = home.join("synthetic").join("cache");
    std::fs::remove_dir_all(&cache).expect("remove cache dir");
    let diagnose = Command::new(env!("CARGO_BIN_EXE_tq"))
        .args([
            "diagnose",
            "--home",
            &home_arg,
            "--mode",
            "synthetic",
            "--port",
            "0",
        ])
        .env_remove("TERMINALQ_MODE")
        .env_remove("TERMINALQ_PORT")
        .output()
        .expect("diagnose missing cache");
    assert!(diagnose.status.success());
    let text = String::from_utf8_lossy(&diagnose.stdout);
    assert!(text.contains("startup_stage: unconfigured"));
    assert!(text.contains("recreate missing state directories"));
    let repaired = run_tq(&["setup", "--home", &home_arg, "--mode", "synthetic"]);
    assert!(repaired.status.success());
    std::fs::set_permissions(&cache, std::fs::Permissions::from_mode(0o777))
        .expect("widen cache mode");
    let config_path = home.join("synthetic").join("config.toml");
    std::fs::set_permissions(&config_path, std::fs::Permissions::from_mode(0o666))
        .expect("widen config mode");
    let drift = Command::new(env!("CARGO_BIN_EXE_tq"))
        .args([
            "diagnose",
            "--home",
            &home_arg,
            "--mode",
            "synthetic",
            "--port",
            "0",
        ])
        .env_remove("TERMINALQ_MODE")
        .env_remove("TERMINALQ_PORT")
        .output()
        .expect("diagnose permission drift");
    assert!(drift.status.success());
    let drift_text = String::from_utf8_lossy(&drift.stdout);
    assert!(drift_text.contains("startup_stage: unconfigured"));
    assert!(drift_text.contains("private permissions"));
    let tightened = run_tq(&["setup", "--home", &home_arg, "--mode", "synthetic"]);
    assert!(tightened.status.success());
    assert_eq!(
        std::fs::metadata(&cache)
            .expect("cache meta")
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert_eq!(
        std::fs::metadata(&config_path)
            .expect("config meta")
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    let ready = Command::new(env!("CARGO_BIN_EXE_tq"))
        .args([
            "diagnose",
            "--home",
            &home_arg,
            "--mode",
            "synthetic",
            "--port",
            "0",
        ])
        .env_remove("TERMINALQ_MODE")
        .env_remove("TERMINALQ_PORT")
        .output()
        .expect("diagnose repaired");
    assert!(ready.status.success());
    assert!(String::from_utf8_lossy(&ready.stdout).contains("startup_stage: prepared"));
    let lock_path = home.join(".setup.lock");
    let _ = std::fs::remove_file(&lock_path);
    let _ = std::fs::remove_dir_all(&lock_path);
    std::fs::create_dir(&lock_path).expect("simulate residual stale lock directory");
    std::fs::write(lock_path.join("owner"), "999999 0\n").expect("dead owner marker");
    let mut children: Vec<std::process::Child> = (0..8)
        .map(|_| {
            Command::new(env!("CARGO_BIN_EXE_tq"))
                .args(["setup", "--home", &home_arg, "--mode", "synthetic"])
                .spawn()
                .expect("spawn concurrent setup")
        })
        .collect();
    for child in &mut children {
        let status = child.wait().expect("wait concurrent setup");
        assert!(
            status.success(),
            "concurrent setup succeeds alongside legacy lock path"
        );
    }
    assert!(!home.join(".setup.lockfile").exists());
    let _ = std::fs::remove_dir_all(&home);
}

#[cfg(unix)]
#[test]
fn unsafe_root_with_missing_descendants_prioritizes_removal_remediation() {
    use std::os::unix::fs::symlink;
    let home = scratch_home("unsafe-root-missing");
    let home_arg = home.to_string_lossy().to_string();
    let setup = run_tq(&["setup", "--home", &home_arg, "--mode", "synthetic"]);
    assert!(setup.status.success());
    let live_root = home.join("live");
    let outside = scratch_home("empty-live-target");
    std::fs::remove_dir_all(&live_root).expect("remove live root");
    symlink(&outside, &live_root).expect("symlink live root to empty dir");
    let diagnose = Command::new(env!("CARGO_BIN_EXE_tq"))
        .args([
            "diagnose",
            "--home",
            &home_arg,
            "--mode",
            "synthetic",
            "--port",
            "0",
        ])
        .env_remove("TERMINALQ_MODE")
        .env_remove("TERMINALQ_PORT")
        .output()
        .expect("diagnose unsafe root");
    assert!(diagnose.status.success());
    let text = String::from_utf8_lossy(&diagnose.stdout);
    assert!(text.contains("startup_stage: unconfigured"));
    assert!(text.contains("Remove symlinked or unsafe state paths"));
    assert!(!text.contains("recreate missing state directories"));
    let second_setup = run_tq(&["setup", "--home", &home_arg, "--mode", "synthetic"]);
    assert!(!second_setup.status.success());
    assert!(String::from_utf8_lossy(&second_setup.stderr).contains("real directory"));
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&outside);
}

#[cfg(unix)]
#[test]
fn diagnose_honors_terminalq_port_for_running_instance() {
    let home = scratch_home("running-env-port");
    let home_arg = home.to_string_lossy().to_string();
    let setup = run_tq(&["setup", "--home", &home_arg, "--mode", "synthetic"]);
    assert!(setup.status.success());
    let reserved = std::net::TcpListener::bind("127.0.0.1:0").expect("reserve port");
    let port = reserved.local_addr().expect("reserved addr").port();
    drop(reserved);
    let port_text = port.to_string();
    let mut child_process = Command::new(env!("CARGO_BIN_EXE_tq"))
        .args(["start", "--home", &home_arg, "--mode", "synthetic"])
        .env("TERMINALQ_PORT", &port_text)
        .env("TERMINALQ_BROWSER", "true")
        .env_remove("TERMINALQ_MODE")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn tq start env port");
    let stdout = child_process.stdout.take().expect("stdout pipe");
    let _child_guard = ChildGuard(child_process);
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    reader.read_line(&mut line).expect("read startup line");
    let diagnose = Command::new(env!("CARGO_BIN_EXE_tq"))
        .args(["diagnose", "--home", &home_arg, "--mode", "synthetic"])
        .env("TERMINALQ_PORT", &port_text)
        .env_remove("TERMINALQ_MODE")
        .output()
        .expect("diagnose env port");
    assert!(diagnose.status.success());
    let text = String::from_utf8_lossy(&diagnose.stdout);
    assert!(text.contains("startup_stage: prepared"));
    assert!(text.contains(&format!("already running on http://127.0.0.1:{port}")));
    let _ = std::fs::remove_dir_all(&home);
}

#[cfg(unix)]
#[test]
fn diagnose_reports_running_terminalq_as_prepared() {
    let home = scratch_home("running-server");
    let home_arg = home.to_string_lossy().to_string();
    let setup = run_tq(&["setup", "--home", &home_arg, "--mode", "synthetic"]);
    assert!(setup.status.success());
    let mut child_process = Command::new(env!("CARGO_BIN_EXE_tq"))
        .args([
            "start",
            "--home",
            &home_arg,
            "--mode",
            "synthetic",
            "--port",
            "0",
        ])
        .env("TERMINALQ_BROWSER", "true")
        .env_remove("TERMINALQ_MODE")
        .env_remove("TERMINALQ_PORT")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn tq start");
    let stdout = child_process.stdout.take().expect("stdout pipe");
    let _child_guard = ChildGuard(child_process);
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    reader.read_line(&mut line).expect("read startup line");
    let url = line
        .split_whitespace()
        .find(|part| part.starts_with("http://127.0.0.1:"))
        .expect("startup URL");
    let address = url.strip_prefix("http://").expect("http URL");
    let port = address
        .rsplit_once(':')
        .expect("host:port")
        .1
        .parse::<u16>()
        .expect("port");
    let diagnose = Command::new(env!("CARGO_BIN_EXE_tq"))
        .args([
            "diagnose",
            "--home",
            &home_arg,
            "--mode",
            "synthetic",
            "--port",
            &port.to_string(),
        ])
        .env_remove("TERMINALQ_MODE")
        .env_remove("TERMINALQ_PORT")
        .output()
        .expect("diagnose running server");
    assert!(diagnose.status.success());
    let text = String::from_utf8_lossy(&diagnose.stdout);
    assert!(text.contains("startup_stage: prepared"));
    assert!(text.contains("already running"));
    let other_home = scratch_home("running-server-other");
    let other_arg = other_home.to_string_lossy().to_string();
    let other_setup = run_tq(&["setup", "--home", &other_arg, "--mode", "synthetic"]);
    assert!(other_setup.status.success());
    let wrong_home = Command::new(env!("CARGO_BIN_EXE_tq"))
        .args([
            "diagnose",
            "--home",
            &other_arg,
            "--mode",
            "synthetic",
            "--port",
            &port.to_string(),
        ])
        .env_remove("TERMINALQ_MODE")
        .env_remove("TERMINALQ_PORT")
        .output()
        .expect("diagnose other home on occupied port");
    assert!(wrong_home.status.success());
    let wrong_text = String::from_utf8_lossy(&wrong_home.stdout);
    assert!(wrong_text.contains("startup_stage: unconfigured"));
    assert!(!wrong_text.contains("already running"));
    let _ = std::fs::remove_dir_all(&other_home);
    let _ = std::fs::remove_dir_all(&home);
}

#[cfg(unix)]
#[test]
fn setup_recovers_interrupted_temp_link_and_reports_unreadable_permissions() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let home = scratch_home("temp-link-recovery");
    let home_arg = home.to_string_lossy().to_string();
    let setup = run_tq(&["setup", "--home", &home_arg, "--mode", "synthetic"]);
    assert!(setup.status.success());
    let config_path = home.join("synthetic").join("config.toml");
    let leftover = home.join("synthetic").join(".config.toml.tmp-999999-0");
    std::fs::hard_link(&config_path, &leftover).expect("simulate crashed publication temp");
    let repaired = run_tq(&["setup", "--home", &home_arg, "--mode", "synthetic"]);
    assert!(
        repaired.status.success(),
        "setup recovers leftover temp hard link"
    );
    assert!(!leftover.exists());
    assert_eq!(
        std::fs::symlink_metadata(&config_path)
            .expect("config metadata")
            .nlink(),
        1
    );
    std::fs::set_permissions(&config_path, std::fs::Permissions::from_mode(0o000))
        .expect("make config unreadable");
    let diagnose = Command::new(env!("CARGO_BIN_EXE_tq"))
        .args([
            "diagnose",
            "--home",
            &home_arg,
            "--mode",
            "synthetic",
            "--port",
            "0",
        ])
        .env_remove("TERMINALQ_MODE")
        .env_remove("TERMINALQ_PORT")
        .output()
        .expect("diagnose unreadable config");
    assert!(diagnose.status.success());
    assert!(
        String::from_utf8_lossy(&diagnose.stdout).contains("chmod 600"),
        "unreadable permissions remediation is truthful"
    );
    let _ = std::fs::remove_dir_all(&home);
}

#[cfg(unix)]
#[test]
fn diagnose_reports_mode_config_drift_as_unconfigured() {
    let home = scratch_home("config-drift");
    let home_arg = home.to_string_lossy().to_string();
    let setup = run_tq(&["setup", "--home", &home_arg, "--mode", "synthetic"]);
    assert!(setup.status.success());
    let config_path = home.join("synthetic").join("config.toml");
    std::fs::write(&config_path, "mode = \"live\"\n").expect("drift config mode");
    let diagnose = Command::new(env!("CARGO_BIN_EXE_tq"))
        .args([
            "diagnose",
            "--home",
            &home_arg,
            "--mode",
            "synthetic",
            "--port",
            "0",
        ])
        .env_remove("TERMINALQ_MODE")
        .env_remove("TERMINALQ_PORT")
        .output()
        .expect("diagnose drifted config");
    assert!(diagnose.status.success());
    let text = String::from_utf8_lossy(&diagnose.stdout);
    assert!(text.contains("startup_stage: unconfigured"));
    assert!(text.contains("Configuration drift"));
    std::fs::write(&config_path, "[other]\nmode = \"synthetic\"\n")
        .expect("table-scoped config drift");
    let tabled = Command::new(env!("CARGO_BIN_EXE_tq"))
        .args([
            "diagnose",
            "--home",
            &home_arg,
            "--mode",
            "synthetic",
            "--port",
            "0",
        ])
        .env_remove("TERMINALQ_MODE")
        .env_remove("TERMINALQ_PORT")
        .output()
        .expect("diagnose table-scoped config");
    assert!(tabled.status.success());
    assert!(
        String::from_utf8_lossy(&tabled.stdout).contains("Configuration drift"),
        "mode inside a table is not top-level mode"
    );
    std::fs::write(&config_path, "mode = \"synthetic\" # selected mode\n")
        .expect("commented valid config");
    let commented = Command::new(env!("CARGO_BIN_EXE_tq"))
        .args([
            "diagnose",
            "--home",
            &home_arg,
            "--mode",
            "synthetic",
            "--port",
            "0",
        ])
        .env_remove("TERMINALQ_MODE")
        .env_remove("TERMINALQ_PORT")
        .output()
        .expect("diagnose commented config");
    assert!(commented.status.success());
    assert!(
        String::from_utf8_lossy(&commented.stdout).contains("startup_stage: prepared"),
        "top-level mode with inline comment is valid"
    );
    std::fs::write(
        &config_path,
        "description = \"\"\"\nmode = \"synthetic\"\n\"\"\"\n",
    )
    .expect("multiline string containing mode text");
    let multiline = Command::new(env!("CARGO_BIN_EXE_tq"))
        .args([
            "diagnose",
            "--home",
            &home_arg,
            "--mode",
            "synthetic",
            "--port",
            "0",
        ])
        .env_remove("TERMINALQ_MODE")
        .env_remove("TERMINALQ_PORT")
        .output()
        .expect("diagnose multiline config");
    assert!(multiline.status.success());
    assert!(
        String::from_utf8_lossy(&multiline.stdout).contains("Configuration drift"),
        "mode text inside multiline string is not a top-level mode key"
    );
    let _ = std::fs::remove_dir_all(&home);
}

#[cfg(unix)]
#[test]
fn diagnose_reports_occupied_default_port_as_unconfigured() {
    let home = scratch_home("port-occupied");
    let home_arg = home.to_string_lossy().to_string();
    let setup = run_tq(&["setup", "--home", &home_arg, "--mode", "synthetic"]);
    assert!(setup.status.success());
    let occupied = std::net::TcpListener::bind("127.0.0.1:0").expect("occupy loopback port");
    let occupied_port = occupied.local_addr().expect("occupied addr").port();
    let diagnose = Command::new(env!("CARGO_BIN_EXE_tq"))
        .args([
            "diagnose",
            "--home",
            &home_arg,
            "--mode",
            "synthetic",
            "--port",
            &occupied_port.to_string(),
        ])
        .env_remove("TERMINALQ_MODE")
        .env_remove("TERMINALQ_PORT")
        .output()
        .expect("diagnose occupied port");
    assert!(diagnose.status.success());
    let text = String::from_utf8_lossy(&diagnose.stdout);
    assert!(text.contains("startup_stage: unconfigured"));
    assert!(text.contains(&format!("Port 127.0.0.1:{occupied_port} is already in use")));
    drop(occupied);
    let recovered = Command::new(env!("CARGO_BIN_EXE_tq"))
        .args([
            "diagnose",
            "--home",
            &home_arg,
            "--mode",
            "synthetic",
            "--port",
            &occupied_port.to_string(),
        ])
        .env_remove("TERMINALQ_MODE")
        .env_remove("TERMINALQ_PORT")
        .output()
        .expect("diagnose after freeing port");
    assert!(recovered.status.success());
    assert!(String::from_utf8_lossy(&recovered.stdout).contains("startup_stage: prepared"));
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn unconfigured_live_start_reports_shared_unconfigured_state() {
    let home = scratch_home("live-unconfigured");
    let home_arg = home.to_string_lossy().to_string();
    let setup = run_tq(&["setup", "--home", &home_arg, "--mode", "live"]);
    assert!(setup.status.success());
    let mut child_process = Command::new(env!("CARGO_BIN_EXE_tq"))
        .args([
            "start", "--home", &home_arg, "--mode", "live", "--port", "0",
        ])
        .env("TERMINALQ_BROWSER", "true")
        .env_remove("TERMINALQ_MODE")
        .env_remove("TERMINALQ_PORT")
        .env_remove("TERMINALQ_LIVE_OPT_IN")
        .env_remove("TERMINALQ_LIVE_ENDPOINT")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn unconfigured live start");
    let stdout = child_process.stdout.take().expect("stdout pipe");
    let _child_guard = ChildGuard(child_process);
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    reader.read_line(&mut line).expect("read startup line");
    assert!(line.starts_with("TerminalQ unconfigured: http://127.0.0.1:"));
    assert!(line.contains("mode=live"));
    assert!(line.contains("status=unconfigured"));
    let url = line
        .split_whitespace()
        .find(|part| part.starts_with("http://127.0.0.1:"))
        .expect("startup URL");
    let address = url.strip_prefix("http://").expect("http URL");
    let mut stream = TcpStream::connect(address).expect("connect chrome");
    stream
        .write_all(b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
        .expect("write chrome request");
    let mut chrome = String::new();
    stream.read_to_string(&mut chrome).expect("read chrome");
    assert!(chrome.contains("src=\"/assets/app.js\""));
    assert!(chrome.contains("terminalq-bootstrap-ready"));
    assert!(!chrome.contains("Local browser application scaffold."));
    let mut stream = TcpStream::connect(address).expect("connect health");
    stream
        .write_all(b"GET /api/v1/health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
        .expect("write health request");
    let mut health = String::new();
    stream.read_to_string(&mut health).expect("read health");
    assert!(health.contains("\"status\":\"unconfigured\""));
    assert!(health.contains("\"mode\":\"live\""));
    assert!(health.contains("Live mode is unconfigured"));
    let _ = std::fs::remove_dir_all(&home);
}

#[cfg(unix)]
#[test]
fn setup_fails_without_touching_active_store_while_server_owns_it() {
    let home = scratch_home("setup-active-server");
    let home_arg = home.to_string_lossy().to_string();
    let (browser_launcher, browser_capture) = install_capture_browser(&home);

    let mut child_process = Command::new(env!("CARGO_BIN_EXE_tq"))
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
        .env("TERMINALQ_BROWSER", &browser_launcher)
        .env("TERMINALQ_BROWSER_CAPTURE", &browser_capture)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn tq start");
    let stdout = child_process.stdout.take().expect("stdout pipe");
    let mut child_guard = ChildGuard(child_process);
    let mut reader = BufReader::new(stdout);
    let mut ready_line = String::new();
    reader.read_line(&mut ready_line).expect("read readiness");
    assert!(ready_line.starts_with("TerminalQ ready: http://127.0.0.1:"));
    let url = ready_line
        .split_whitespace()
        .find(|part| part.starts_with("http://127.0.0.1:"))
        .expect("ready URL");
    let address = url.strip_prefix("http://").expect("http URL");

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while !browser_capture.is_file() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let handoff_text =
        std::fs::read_to_string(&browser_capture).expect("launcher records private handoff path");
    let handoff_path = PathBuf::from(handoff_text.lines().next().expect("handoff path line"));
    let handoff = std::fs::read_to_string(&handoff_path).expect("read private browser handoff");
    let bootstrap_secret = handoff
        .split_once("let bootstrapSecret=\"")
        .and_then(|(_, tail)| tail.split_once('"'))
        .map(|(secret, _)| secret)
        .expect("handoff contains one-time secret");
    let body = format!(r#"{{"secret":"{bootstrap_secret}"}}"#);
    let bootstrap_request = format!(
        "POST /api/v1/session/bootstrap HTTP/1.1\r\nHost: {address}\r\nOrigin: http://{address}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let established = http_request(address, &bootstrap_request);
    assert!(established.starts_with("HTTP/1.1 200"), "{established}");
    let session_cookie = header_values(&established, "set-cookie")[0]
        .strip_suffix("; HttpOnly; SameSite=Strict; Path=/api/v1")
        .expect("canonical authenticated session cookie")
        .to_owned();

    let submission_body = format!(
        r#"{{"prompt":{:?},"idempotency_key":"active-setup:0001","expected_revision":0}}"#,
        terminalq_runtime::submission::NIGHT_WIRE_STARTER_PROMPT
    );
    let submission = http_request(
        address,
        &format!(
            "POST /api/v1/rooms/room_night_wire/submissions HTTP/1.1\r\nHost: {address}\r\nOrigin: http://{address}\r\nContent-Type: application/json\r\nCookie: {session_cookie}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{submission_body}",
            submission_body.len()
        ),
    );
    assert!(submission.starts_with("HTTP/1.1 200"), "{submission}");

    let store = home.join("synthetic/store.sqlite3");
    let wal_path = PathBuf::from(format!("{}-wal", store.display()));
    let shm_path = PathBuf::from(format!("{}-shm", store.display()));
    assert!(
        wal_path.is_file(),
        "active server has an uncheckpointed WAL"
    );
    assert!(shm_path.is_file(), "active server has its SHM sidecar");
    let store_before = std::fs::read(&store).expect("read active store image");
    let wal_before_len = std::fs::metadata(&wal_path)
        .expect("active WAL metadata")
        .len();

    for attempt in 0..3 {
        let setup = run_tq(&["setup", "--home", &home_arg, "--mode", "synthetic"]);
        assert!(
            !setup.status.success(),
            "setup attempt {attempt} unexpectedly succeeded while server owns store"
        );
        let stderr = String::from_utf8_lossy(&setup.stderr);
        assert!(
            stderr.contains("already in use by another TerminalQ server"),
            "setup attempt {attempt} did not report active ownership: {stderr}"
        );
    }
    assert_eq!(
        std::fs::read(&store).expect("read store after rejected setup"),
        store_before,
        "rejected setup must not mutate the active store image"
    );
    let wal_after_len = std::fs::metadata(&wal_path)
        .expect("active WAL remains present after rejected setup")
        .len();
    assert!(
        wal_after_len >= wal_before_len,
        "rejected setup must not truncate or unlink the active WAL"
    );
    assert!(
        shm_path.is_file(),
        "rejected setup must not unlink the active SHM sidecar"
    );

    let health = http_request(
        address,
        &format!("GET /api/v1/health HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"),
    );
    assert!(health.starts_with("HTTP/1.1 200"), "{health}");
    assert!(health.contains("\"status\":\"ok\""), "{health}");

    child_guard.0.kill().expect("stop tq start");
    child_guard.0.wait().expect("wait for tq start");
    let final_setup = run_tq(&["setup", "--home", &home_arg, "--mode", "synthetic"]);
    assert!(
        final_setup.status.success(),
        "setup succeeds after server releases store ownership"
    );
    let _ = std::fs::remove_dir_all(&home);
}

#[cfg(unix)]
#[test]
fn concurrent_setup_and_start_serialize_without_store_corruption() {
    use std::os::unix::fs::PermissionsExt;

    let home = scratch_home("concurrent-setup-start");
    let home_arg = home.to_string_lossy().to_string();
    let browser_launcher = home.join("concurrent-browser");
    std::fs::write(&browser_launcher, "#!/bin/sh\nexit 0\n").expect("write fake browser");
    std::fs::set_permissions(&browser_launcher, std::fs::Permissions::from_mode(0o700))
        .expect("make fake browser executable");

    let mut start_child = Command::new(env!("CARGO_BIN_EXE_tq"))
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
        .env("TERMINALQ_BROWSER", &browser_launcher)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn concurrent tq start");
    let start_stdout = start_child.stdout.take().expect("start stdout pipe");
    let setup = run_tq(&["setup", "--home", &home_arg, "--mode", "synthetic"]);

    let mut ready_line = String::new();
    {
        let mut reader = BufReader::new(start_stdout);
        reader
            .read_line(&mut ready_line)
            .expect("read concurrent start readiness line");
    }
    let start_ready = ready_line.starts_with("TerminalQ ready: http://127.0.0.1:");
    if setup.status.success() {
        assert!(
            String::from_utf8_lossy(&setup.stdout).contains("setup complete: mode=synthetic"),
            "concurrent setup success was not reported"
        );
    } else {
        let stderr = String::from_utf8_lossy(&setup.stderr);
        assert!(
            stderr.contains("already in use by another TerminalQ server"),
            "concurrent setup failed for an unexpected reason: {stderr}"
        );
        assert!(
            start_ready,
            "setup failed ownership without the concurrent server reaching readiness"
        );
    }
    assert!(
        setup.status.success() || start_ready,
        "concurrent setup and start both failed"
    );
    if start_ready {
        let url = ready_line
            .split_whitespace()
            .find(|part| part.starts_with("http://127.0.0.1:"))
            .expect("ready URL");
        let address = url.strip_prefix("http://").expect("http URL");
        let health = http_request(
            address,
            &format!("GET /api/v1/health HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"),
        );
        assert!(health.starts_with("HTTP/1.1 200"), "{health}");
        assert!(health.contains("\"status\":\"ok\""), "{health}");
        start_child.kill().expect("stop concurrent tq start");
        start_child.wait().expect("wait for concurrent tq start");
    } else {
        let output = start_child
            .wait_with_output()
            .expect("collect failed concurrent tq start");
        assert!(!output.status.success());
        assert!(
            !String::from_utf8_lossy(&output.stdout).contains("TerminalQ ready"),
            "failed concurrent start reported false readiness"
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("already in use by another TerminalQ server"),
            "failed concurrent start did not report ownership: {stderr}"
        );
        assert!(
            setup.status.success(),
            "start failed ownership without setup succeeding"
        );
    }
    let final_setup = run_tq(&["setup", "--home", &home_arg, "--mode", "synthetic"]);
    assert!(
        final_setup.status.success(),
        "repeat setup succeeds after concurrent processes finish"
    );
    let diagnose = run_tq(&[
        "diagnose",
        "--home",
        &home_arg,
        "--mode",
        "synthetic",
        "--port",
        "0",
    ]);
    assert!(diagnose.status.success(), "diagnose succeeds");
    assert!(
        String::from_utf8_lossy(&diagnose.stdout).contains("startup_stage: prepared"),
        "concurrent setup/start left the store unprepared"
    );
    let _ = std::fs::remove_dir_all(&home);
}

#[cfg(unix)]
#[test]
fn start_with_allowed_origin_creates_private_remote_handoff_and_accepts_https_origin() {
    use std::os::unix::fs::PermissionsExt;

    const ALLOWED_ORIGIN: &str = "https://desk.example.test:7313";
    let home = scratch_home("remote-origin");
    let home_arg = home.to_string_lossy().to_string();

    let bad_scheme = run_tq(&[
        "start",
        "--home",
        &home_arg,
        "--mode",
        "synthetic",
        "--port",
        "0",
        "--allowed-origin",
        "http://desk.example.test:7313",
    ]);
    assert_eq!(bad_scheme.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&bad_scheme.stderr).contains("invalid allowed origin"));

    let setup_with_origin = run_tq(&[
        "setup",
        "--home",
        &home_arg,
        "--mode",
        "synthetic",
        "--allowed-origin",
        ALLOWED_ORIGIN,
    ]);
    assert_eq!(setup_with_origin.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&setup_with_origin.stderr)
            .contains("--allowed-origin is only valid for start")
    );

    let mut child_process = Command::new(env!("CARGO_BIN_EXE_tq"))
        .args([
            "start",
            "--home",
            &home_arg,
            "--mode",
            "synthetic",
            "--port",
            "0",
            "--allowed-origin",
            ALLOWED_ORIGIN,
        ])
        .env_remove("TERMINALQ_MODE")
        .env_remove("TERMINALQ_HOME")
        .env_remove("TERMINALQ_PORT")
        .env_remove("TERMINALQ_ALLOWED_ORIGIN")
        .env("TERMINALQ_BROWSER", "")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn tq start --allowed-origin");
    let stdout = child_process.stdout.take().expect("stdout pipe");
    let _child_guard = ChildGuard(child_process);
    let mut reader = BufReader::new(stdout);
    let mut ready_line = String::new();
    reader.read_line(&mut ready_line).expect("read readiness");
    assert!(ready_line.starts_with("TerminalQ ready: http://127.0.0.1:"));
    assert!(ready_line.contains(&format!("allowed_origin={ALLOWED_ORIGIN}")));
    let url = ready_line
        .split_whitespace()
        .find(|part| part.starts_with("http://127.0.0.1:"))
        .expect("ready URL");
    let address = url.strip_prefix("http://").expect("http URL");
    let handoff_path_raw = ready_line
        .trim_end()
        .split_once(" remote_handoff=")
        .map(|(_, path)| path)
        .expect("remote_handoff path");
    let handoff_path = PathBuf::from(
        handoff_path_raw
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .expect("quoted remote_handoff path"),
    );
    assert_eq!(
        handoff_path.parent(),
        Some(home.join("synthetic/runtime").as_path())
    );
    assert_eq!(
        std::fs::symlink_metadata(&handoff_path)
            .expect("remote handoff metadata")
            .permissions()
            .mode()
            & 0o777,
        0o600
    );

    let handoff_text = std::fs::read_to_string(&handoff_path).expect("read remote handoff");
    let mut origin_line = None;
    let mut secret_line = None;
    let mut expires_line = None;
    for line in handoff_text.lines() {
        if let Some(v) = line.strip_prefix("origin=") {
            origin_line = Some(v);
        } else if let Some(v) = line.strip_prefix("bootstrap_secret=") {
            secret_line = Some(v);
        } else if let Some(v) = line.strip_prefix("expires_in_seconds=") {
            expires_line = Some(v);
        }
    }
    let secret = secret_line.expect("bootstrap_secret line");
    assert_eq!(origin_line, Some(ALLOWED_ORIGIN));
    assert!(
        !handoff_text.contains("bootstrap_url="),
        "remote handoff must never embed bootstrap secret in a URL"
    );
    assert_eq!(expires_line, Some("600"));
    assert_eq!(secret.len(), 64);
    assert!(!ready_line.contains(secret));
    assert!(!handoff_path.to_string_lossy().contains(secret));

    let body = format!(r#"{{"secret":"{secret}"}}"#);
    let bootstrap_request = format!(
        "POST /api/v1/session/bootstrap HTTP/1.1\r\nHost: {address}\r\nOrigin: {ALLOWED_ORIGIN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let established = http_request(address, &bootstrap_request);
    assert!(established.starts_with("HTTP/1.1 200"));
    let session_cookies = header_values(&established, "set-cookie");
    assert_eq!(session_cookies.len(), 1);
    let cookie_attrs = session_cookies[0]
        .split_once(';')
        .map_or("", |(_, attrs)| attrs);
    assert!(
        session_cookies[0].ends_with("; HttpOnly; Secure; SameSite=Strict; Path=/api/v1"),
        "expected Secure session cookie suffix, got attributes: ;{cookie_attrs}"
    );

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while handoff_path.exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert!(
        !handoff_path.exists(),
        "remote handoff file must be deleted after bootstrap exchange"
    );

    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn diagnose_rejects_503_or_legacy_ready_and_accepts_status_ok_health_probe() {
    let home = scratch_home("diagnose-health-parse");
    let home_arg = home.to_string_lossy().to_string();
    let setup = run_tq(&["setup", "--home", &home_arg, "--mode", "synthetic"]);
    assert!(setup.status.success(), "setup failed");

    let config =
        terminalq_api::config::AppConfig::new(&home, terminalq_api::config::Mode::Synthetic);
    let instance_id = terminalq_api::health::instance_identity(&config);

    // 1. Mock HTTP/1.1 503 carrying `"status":"ok"` must be rejected by `tq diagnose`.
    let listener_503 = std::net::TcpListener::bind("127.0.0.1:0").expect("bind 503 mock");
    let port_503 = listener_503.local_addr().expect("503 addr").port();
    let id_503 = instance_id.clone();
    let mock_503 = std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener_503.accept() {
            let mut req_buf = [0u8; 512];
            let _ = stream.read(&mut req_buf);
            let body = format!(r#"{{"status":"ok","mode":"synthetic","instance_id":"{id_503}"}}"#);
            let resp = format!(
                "HTTP/1.1 503 Service Unavailable\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });
    let diag_503 = run_tq(&[
        "diagnose",
        "--home",
        &home_arg,
        "--mode",
        "synthetic",
        "--port",
        &port_503.to_string(),
    ]);
    let _ = mock_503.join();
    let out_503 = String::from_utf8_lossy(&diag_503.stdout);
    assert!(
        out_503.contains("startup_stage: unconfigured"),
        "503 response must not be accepted as running TerminalQ: {out_503}"
    );

    // 2. Mock HTTP/1.1 200 carrying legacy `"status":"ready"` must be rejected by `tq diagnose`.
    let listener_legacy = std::net::TcpListener::bind("127.0.0.1:0").expect("bind legacy mock");
    let port_legacy = listener_legacy.local_addr().expect("legacy addr").port();
    let id_legacy = instance_id.clone();
    let mock_legacy = std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener_legacy.accept() {
            let mut req_buf = [0u8; 512];
            let _ = stream.read(&mut req_buf);
            let body =
                format!(r#"{{"status":"ready","mode":"synthetic","instance_id":"{id_legacy}"}}"#);
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });
    let diag_legacy = run_tq(&[
        "diagnose",
        "--home",
        &home_arg,
        "--mode",
        "synthetic",
        "--port",
        &port_legacy.to_string(),
    ]);
    let _ = mock_legacy.join();
    let out_legacy = String::from_utf8_lossy(&diag_legacy.stdout);
    assert!(
        out_legacy.contains("startup_stage: unconfigured"),
        "legacy status=ready must not be accepted as running TerminalQ: {out_legacy}"
    );

    // 3. Mock HTTP/1.1 200 carrying `"status":"ok"` + matching mode & instance_id is accepted!
    let listener_ok = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ok mock");
    let port_ok = listener_ok.local_addr().expect("ok addr").port();
    let mock_ok = std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener_ok.accept() {
            let mut req_buf = [0u8; 512];
            let _ = stream.read(&mut req_buf);
            let body =
                format!(r#"{{"status":"ok","mode":"synthetic","instance_id":"{instance_id}"}}"#);
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });
    let diag_ok = run_tq(&[
        "diagnose",
        "--home",
        &home_arg,
        "--mode",
        "synthetic",
        "--port",
        &port_ok.to_string(),
    ]);
    let _ = mock_ok.join();
    let out_ok = String::from_utf8_lossy(&diag_ok.stdout);
    assert!(
        diag_ok.status.success() && out_ok.contains("startup_stage: prepared"),
        "valid status=ok health probe must be accepted: {out_ok}"
    );

    let _ = std::fs::remove_dir_all(&home);
}

#[cfg(unix)]
#[test]
fn non_utf8_port_and_allowed_origin_env_vars_return_explicit_cli_errors() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let home = scratch_home("non-utf8-env");
    let home_arg = home.to_string_lossy().to_string();
    let bad_utf8 = OsString::from_vec(vec![0xff, 0xfe]);

    let bad_port = Command::new(env!("CARGO_BIN_EXE_tq"))
        .args(["diagnose", "--home", &home_arg, "--mode", "synthetic"])
        .env("TERMINALQ_PORT", &bad_utf8)
        .env_remove("TERMINALQ_HOME")
        .env_remove("TERMINALQ_MODE")
        .output()
        .expect("run tq diagnose with non-utf8 port");
    assert!(
        !bad_port.status.success(),
        "non-UTF-8 TERMINALQ_PORT must fail"
    );
    let port_stderr = String::from_utf8_lossy(&bad_port.stderr);
    assert!(
        port_stderr.contains("invalid port"),
        "expected explicit invalid port error, got: {port_stderr}"
    );

    let bad_origin = Command::new(env!("CARGO_BIN_EXE_tq"))
        .args([
            "start",
            "--home",
            &home_arg,
            "--mode",
            "synthetic",
            "--port",
            "0",
        ])
        .env("TERMINALQ_ALLOWED_ORIGIN", &bad_utf8)
        .env_remove("TERMINALQ_HOME")
        .env_remove("TERMINALQ_MODE")
        .env_remove("TERMINALQ_PORT")
        .output()
        .expect("run tq start with non-utf8 allowed origin");
    assert!(
        !bad_origin.status.success(),
        "non-UTF-8 TERMINALQ_ALLOWED_ORIGIN must fail"
    );
    let origin_stderr = String::from_utf8_lossy(&bad_origin.stderr);
    assert!(
        origin_stderr.contains("invalid allowed origin"),
        "expected explicit invalid allowed origin error, got: {origin_stderr}"
    );

    let _ = std::fs::remove_dir_all(&home);
}
