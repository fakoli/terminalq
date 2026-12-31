//! `tq start`: bind 127.0.0.1, launch the browser and serve the local app.

use crate::setup;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use terminalq_api::auth::{
    AuthState, BOOTSTRAP_LIFETIME, BootstrapSecret, REMOTE_BOOTSTRAP_LIFETIME,
};
use terminalq_api::config::{AppConfig, Mode};
use terminalq_api::health::{HealthReport, HealthStatus, LiveDependencies, current_utc_timestamp};
use terminalq_api::live_portfolio::load_live_adapters_config;
use terminalq_api::live_starter_seed::ensure_live_starter_workspace;
use terminalq_api::policy_guard::AllowedOrigin;
use terminalq_api::server::{
    ServerError, bind, initialize_services_with_ownership_and_preferences,
    serve_on_with_auth_and_services,
};

static HANDOFF_SEQUENCE: AtomicU64 = AtomicU64::new(0);
const HANDOFF_FILE_LIFETIME: std::time::Duration = BOOTSTRAP_LIFETIME;

struct BrowserHandoff {
    path: PathBuf,
}

impl BrowserHandoff {
    fn create(
        config: &AppConfig,
        local: SocketAddr,
        secret: &BootstrapSecret,
    ) -> Result<Self, String> {
        let runtime_dir = config.runtime_dir();
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let application_origin = format!("http://{local}");
        let html_prefix = r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="referrer" content="no-referrer"><title>Starting TerminalQ</title></head><body><p>Opening TerminalQ…</p><button id="open-terminalq" type="button">Open TerminalQ</button><script>let bootstrapSecret=""#;
        let handoff_lifetime_ms = HANDOFF_FILE_LIFETIME.as_millis();
        let html_suffix = format!(
            r#"";const applicationOrigin="{application_origin}";let terminalqWindow;window.addEventListener("message",event=>{{if(event.source!==terminalqWindow||event.origin!==applicationOrigin)return;if(event.data?.type==="terminalq-bootstrap-ready"){{terminalqWindow.postMessage({{type:"terminalq-bootstrap",secret:bootstrapSecret}},applicationOrigin)}}else if(event.data?.type==="terminalq-bootstrap-complete"){{bootstrapSecret="";window.close()}}}});function openTerminalQ(){{terminalqWindow=window.open(`${{applicationOrigin}}/`,"terminalq")}}document.getElementById("open-terminalq").addEventListener("click",openTerminalQ);openTerminalQ();setTimeout(()=>{{bootstrapSecret="";window.close()}},{handoff_lifetime_ms})</script></body></html>"#,
        );

        for _ in 0..16 {
            let sequence = HANDOFF_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let path = runtime_dir.join(format!(
                ".browser-bootstrap-{}-{nonce}-{sequence}.html",
                std::process::id()
            ));
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            match options.open(&path) {
                Ok(mut file) => {
                    let write_result = file
                        .write_all(html_prefix.as_bytes())
                        .and_then(|()| file.write_all(secret.expose_for_launcher().as_bytes()))
                        .and_then(|()| file.write_all(html_suffix.as_bytes()))
                        .and_then(|()| file.sync_all());
                    if let Err(error) = write_result {
                        drop(file);
                        let _ = fs::remove_file(&path);
                        return Err(format!("cannot create private browser handoff: {error}"));
                    }
                    return Ok(Self { path });
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => {
                    return Err(format!("cannot create private browser handoff: {error}"));
                }
            }
        }
        Err("cannot allocate private browser handoff".to_owned())
    }
}

impl Drop for BrowserHandoff {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

struct RemoteBootstrapHandoff {
    path: PathBuf,
}

impl RemoteBootstrapHandoff {
    fn create(
        config: &AppConfig,
        allowed_origin: &AllowedOrigin,
        secret: &BootstrapSecret,
    ) -> Result<Self, String> {
        let runtime_dir = config.runtime_dir();
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let origin = allowed_origin.origin();
        let expires_in_seconds = REMOTE_BOOTSTRAP_LIFETIME.as_secs();

        for _ in 0..16 {
            let sequence = HANDOFF_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let path = runtime_dir.join(format!(
                ".remote-bootstrap-{}-{nonce}-{sequence}.txt",
                std::process::id()
            ));
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            match options.open(&path) {
                Ok(mut file) => {
                    let prefix = format!("origin={origin}\nbootstrap_secret=");
                    let suffix = format!("\nexpires_in_seconds={expires_in_seconds}\n");
                    let exposed = secret.expose_for_launcher().as_bytes();
                    let write_result = file
                        .write_all(prefix.as_bytes())
                        .and_then(|()| file.write_all(exposed))
                        .and_then(|()| file.write_all(suffix.as_bytes()))
                        .and_then(|()| file.sync_all());
                    if let Err(error) = write_result {
                        drop(file);
                        let _ = fs::remove_file(&path);
                        return Err(format!("cannot create private remote handoff: {error}"));
                    }
                    return Ok(Self { path });
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => {
                    return Err(format!("cannot create private remote handoff: {error}"));
                }
            }
        }
        Err("cannot allocate private remote handoff".to_owned())
    }
}

impl Drop for RemoteBootstrapHandoff {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn launch_browser(handoff: &Path) -> Result<(), String> {
    let program = std::env::var_os("TERMINALQ_BROWSER").unwrap_or_else(default_browser_launcher);
    if program.is_empty() {
        return Err("browser launcher is not configured".to_owned());
    }
    let mut child = Command::new(program)
        .arg(handoff)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("cannot launch local browser: {error}"))?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

fn default_browser_launcher() -> std::ffi::OsString {
    #[cfg(target_os = "macos")]
    {
        return "open".into();
    }
    #[cfg(target_os = "linux")]
    {
        "xdg-open".into()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        std::ffi::OsString::new()
    }
}

fn write_readiness(
    config: &AppConfig,
    live: &LiveDependencies,
    local: SocketAddr,
    remote: Option<(&AllowedOrigin, &Path)>,
) -> Result<(), String> {
    let mut stdout = io::stdout().lock();
    let report = HealthReport::for_config(config, live);
    let remote_suffix = match remote {
        Some((origin, handoff_path)) => format!(
            " allowed_origin={} remote_handoff={:?}",
            origin.origin(),
            handoff_path
        ),
        None => String::new(),
    };
    match report.status {
        HealthStatus::Ok => {
            writeln!(
                stdout,
                "TerminalQ ready: http://{local} mode={} status=ready{remote_suffix}",
                config.mode.as_str()
            )
            .map_err(|error| format!("cannot write readiness: {error}"))?;
        }
        HealthStatus::Degraded | HealthStatus::Unconfigured => {
            writeln!(
                stdout,
                "TerminalQ unconfigured: http://{local} mode={} status={} remediation={}{remote_suffix}",
                config.mode.as_str(),
                report.status.as_str(),
                report.primary_remediation().unwrap_or("none")
            )
            .map_err(|error| format!("cannot write readiness: {error}"))?;
        }
    }
    stdout
        .flush()
        .map_err(|error| format!("cannot flush readiness: {error}"))
}

enum ActiveHandoff {
    LocalBrowser(BrowserHandoff),
    RemoteOrigin(RemoteBootstrapHandoff),
}

impl ActiveHandoff {
    fn path(&self) -> &Path {
        match self {
            Self::LocalBrowser(handoff) => &handoff.path,
            Self::RemoteOrigin(handoff) => &handoff.path,
        }
    }
}

/// Starts the local application, launches its private browser handoff and reports readiness.
pub fn run_blocking(config: &AppConfig, live: &LiveDependencies, port: u16) -> Result<(), String> {
    run_blocking_with_allowed_origin(config, live, port, None)
}

/// Starts the local application on loopback, optionally enabling one opt-in HTTPS
/// origin with a private one-time remote bootstrap handoff file instead of launching a local browser.
pub fn run_blocking_with_allowed_origin(
    config: &AppConfig,
    live: &LiveDependencies,
    port: u16,
    allowed_origin: Option<AllowedOrigin>,
) -> Result<(), String> {
    if config.mode == Mode::Live && live.opt_in {
        terminalq_api::router_access::authorization(live.endpoint.as_deref().unwrap_or_default())?;
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("cannot start async runtime: {error}"))?;
    runtime.block_on(async {
        setup::prepare(config).map_err(|error| format!("setup failed: {error}"))?;
        let ownership = Arc::new(
            terminalq_store::startup::acquire_local_ownership(&config.store_path()).map_err(
                |error| {
                    ServerError::Store {
                        message: error.to_string(),
                    }
                    .to_string()
                },
            )?,
        );
        let account_path = setup::account_path(config).map_err(|error| error.to_string())?;
        let (_, coordinated_pool) =
            crate::backup::initialize_application_store_for_runtime(&config.store_path())
                .await
                .map_err(|error| {
                    ServerError::Store {
                        message: error.to_string(),
                    }
                    .to_string()
                })?;
        let preferences = coordinated_pool.preference_store();
        let live_model_id = if matches!(config.mode, Mode::Live) {
            load_live_adapters_config(config, live.opt_in).model_id
        } else {
            None
        };
        if matches!(config.mode, Mode::Live) {
            ensure_live_starter_workspace(
                preferences.pool(),
                live_model_id.as_deref(),
                &current_utc_timestamp(),
            )
            .await
            .map_err(|error| format!("cannot seed live starter workspace: {error}"))?;
        }
        let service_ownership = Arc::clone(&ownership);
        let run_result = async move {
            let prepared = initialize_services_with_ownership_and_preferences(
                config,
                service_ownership,
                preferences.clone(),
            )
            .await
            .map_err(|error| error.to_string())?;
            let (listener, local) = bind(port)
                .await
                .map_err(|error: ServerError| error.to_string())?;
            let mut prepared = prepared.with_live_dependencies(live);
            if let Some(model_id) = live_model_id {
                prepared = prepared.with_local_anvil_model_id(model_id);
            }
            if let Some(path) = account_path {
                let accounts = terminalq_api::accounts::Accounts::open(&path, preferences)
                    .await?
                    .with_browser_access(
                        config.mode,
                        live.opt_in,
                        local.port(),
                        allowed_origin.as_ref(),
                    )?
                    .with_test_bed(config, live.opt_in, allowed_origin.as_ref())?;
                let auth = AuthState::for_accounts(config.mode, accounts)
                    .with_allowed_origin(allowed_origin);
                let services = prepared.start_dispatcher();
                write_readiness(config, live, local, None)?;
                return serve_on_with_auth_and_services(
                    listener,
                    config.clone(),
                    live.clone(),
                    auth,
                    services,
                )
                .await
                .map_err(|error| error.to_string());
            }
            let (auth, bootstrap) = match allowed_origin.as_ref() {
                Some(origin) => AuthState::generate_for_remote_origin(config.mode, origin.clone()),
                None => AuthState::generate_for_launcher(config.mode),
            }
            .map_err(|error| format!("cannot initialize local authentication: {error}"))?;
            let services = prepared.start_dispatcher();
            let (handoff, handoff_lifetime) = match allowed_origin.as_ref() {
                Some(origin) => (
                    ActiveHandoff::RemoteOrigin(RemoteBootstrapHandoff::create(
                        config, origin, &bootstrap,
                    )?),
                    REMOTE_BOOTSTRAP_LIFETIME,
                ),
                None => (
                    ActiveHandoff::LocalBrowser(BrowserHandoff::create(config, local, &bootstrap)?),
                    HANDOFF_FILE_LIFETIME,
                ),
            };
            drop(bootstrap);
            let cleanup_path = handoff.path().to_path_buf();
            let cleanup_auth = auth.clone();
            let cleanup = tokio::spawn(async move {
                let deadline = tokio::time::Instant::now() + handoff_lifetime;
                while cleanup_auth.bootstrap_pending() && tokio::time::Instant::now() < deadline {
                    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                }
                cleanup_auth.expire_bootstrap();
                let _ = fs::remove_file(cleanup_path);
            });
            let server = tokio::spawn(serve_on_with_auth_and_services(
                listener,
                config.clone(),
                live.clone(),
                auth,
                services,
            ));
            if allowed_origin.is_none() {
                if let Err(error) = launch_browser(handoff.path()) {
                    cleanup.abort();
                    server.abort();
                    let _ = server.await;
                    return Err(error);
                }
            }
            let remote_meta = allowed_origin
                .as_ref()
                .map(|origin| (origin, handoff.path()));
            if let Err(error) = write_readiness(config, live, local, remote_meta) {
                cleanup.abort();
                server.abort();
                let _ = server.await;
                return Err(error);
            }
            let server_result = server
                .await
                .map_err(|_| "local server task stopped unexpectedly".to_owned())?
                .map_err(|error| error.to_string());
            cleanup.abort();
            server_result
        }
        .await;
        let close_result = coordinated_pool
            .close()
            .await
            .map_err(|error| format!("cannot close coordinated store pool: {error}"));
        drop(ownership);
        run_result.and(close_result)
    })
}
