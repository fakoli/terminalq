//! `tq start`: bind 127.0.0.1, launch the browser and serve the local app.

use crate::setup;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use terminalq_api::auth::{AuthState, BOOTSTRAP_LIFETIME, BootstrapSecret};
use terminalq_api::config::AppConfig;
use terminalq_api::health::{HealthReport, HealthStatus, LiveDependencies};
use terminalq_api::server::{ServerError, bind, serve_on_with_auth};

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
        let html_prefix = format!(
            r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="referrer" content="no-referrer"><title>Starting TerminalQ</title></head><body><p>Opening TerminalQ…</p><button id="open-terminalq" type="button">Open TerminalQ</button><script>let bootstrapSecret=""#,
        );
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
        return "xdg-open".into();
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        std::ffi::OsString::new()
    }
}

fn write_maintenance_warning(writer: &mut impl Write, warning: Option<&str>) -> io::Result<()> {
    if let Some(warning) = warning {
        writeln!(writer, "TerminalQ store maintenance warning: {warning}")?;
        writer.flush()?;
    }
    Ok(())
}

/// Starts the local application, launches its private browser handoff and reports readiness.
pub fn run_blocking(config: &AppConfig, live: &LiveDependencies, port: u16) -> Result<(), String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("cannot start async runtime: {error}"))?;
    runtime.block_on(async {
        setup::prepare(config).map_err(|error| format!("setup failed: {error}"))?;
        let (store, coordinated_pool) =
            crate::backup::initialize_application_store_for_runtime(&config.store_path())
                .await
                .map_err(|error| format!("store initialization failed: {error}"))?;
        {
            let mut stderr = io::stderr().lock();
            write_maintenance_warning(&mut stderr, store.maintenance_warning.as_deref())
                .map_err(|error| format!("cannot write store maintenance warning: {error}"))?;
        }
        let (auth, bootstrap) = AuthState::generate_for_launcher(config.mode)
            .map_err(|error| format!("cannot initialize local authentication: {error}"))?;
        let (listener, local) = bind(port)
            .await
            .map_err(|error: ServerError| error.to_string())?;
        let handoff = BrowserHandoff::create(config, local, &bootstrap)?;
        drop(bootstrap);
        let cleanup_path = handoff.path.clone();
        let cleanup_auth = auth.clone();
        tokio::spawn(async move {
            let deadline = tokio::time::Instant::now() + HANDOFF_FILE_LIFETIME;
            while cleanup_auth.bootstrap_pending() && tokio::time::Instant::now() < deadline {
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
            cleanup_auth.expire_bootstrap();
            let _ = fs::remove_file(cleanup_path);
        });
        let preferences = coordinated_pool.preference_store();
        let server_config = config.clone();
        let server_live = live.clone();
        let server = tokio::spawn(async move {
            let result = serve_on_with_auth(
                listener,
                server_config,
                server_live,
                auth,
                preferences,
            )
            .await
            .map_err(|error| error.to_string());
            let close = coordinated_pool
                .close()
                .await
                .map_err(|error| format!("cannot close coordinated store pool: {error}"));
            result.and(close)
        });
        if let Err(error) = launch_browser(&handoff.path) {
            server.abort();
            return Err(error);
        }
        {
            let mut stdout = io::stdout().lock();
            let report = HealthReport::for_config(config, live);
            match report.status {
                HealthStatus::Ready => {
                    writeln!(
                        stdout,
                        "TerminalQ ready: http://{local} mode={} status=ready",
                        config.mode.as_str()
                    )
                    .map_err(|error| format!("cannot write readiness: {error}"))?;
                }
                HealthStatus::Unconfigured => {
                    writeln!(
                        stdout,
                        "TerminalQ unconfigured: http://{local} mode={} status=unconfigured remediation={}",
                        config.mode.as_str(),
                        report.remediation.as_deref().unwrap_or("none")
                    )
                    .map_err(|error| format!("cannot write readiness: {error}"))?;
                }
            }
            stdout
                .flush()
                .map_err(|error| format!("cannot flush readiness: {error}"))?;
        }
        server
            .await
            .map_err(|_| "local server task stopped unexpectedly".to_owned())?
            .map_err(|error| error.to_string())?;
        Ok::<(), String>(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maintenance_warning_is_written_to_the_operator_stream() {
        let mut output = Vec::new();
        write_maintenance_warning(
            &mut output,
            Some("store switch committed but parent sync failed"),
        )
        .unwrap();
        assert_eq!(
            String::from_utf8(output).unwrap(),
            "TerminalQ store maintenance warning: store switch committed but parent sync failed\n"
        );
    }
}
