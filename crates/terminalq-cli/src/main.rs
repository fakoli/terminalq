//! TerminalQ `tq` command-line binary skeleton.
//!
//! The binary links the API, domain, store and runtime crates. Lifecycle
//! commands (`setup`, `start`, `diagnose`) are implemented in later tasks.

#![forbid(unsafe_code)]

use terminalq_api::{CRATE_NAME as API_CRATE_NAME, startup_identity};
use terminalq_runtime::CRATE_NAME as RUNTIME_CRATE_NAME;

/// Short identifier of the CLI crate used in diagnostics.
pub const CRATE_NAME: &str = "terminalq-cli";

/// Binary name installed by Cargo.
pub const BINARY_NAME: &str = "tq";

/// Returns a short, credential-free startup summary for the command line.
pub fn startup_summary() -> String {
    let identity = startup_identity();
    format!(
        "{BINARY_NAME} skeleton: api={} runtime={} domain_model={} store_schema={} mode={}",
        API_CRATE_NAME,
        RUNTIME_CRATE_NAME,
        identity.domain_model_version,
        identity.store_schema_version,
        identity.default_mode
    )
}

fn main() {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let Some(command) = args.first().map(String::as_str) else {
        print_usage();
        std::process::exit(2);
    };
    if matches!(command, "--help" | "-h" | "help")
        || args
            .iter()
            .skip(1)
            .any(|arg| arg == "--help" || arg == "-h")
    {
        if command == "portfolio" {
            println!("{}", terminalq_cli::portfolio_import::USAGE);
        } else if command == "admin" {
            println!("{}", terminalq_cli::privacy_admin::USAGE);
        } else if command == "edgar" {
            println!("{}", terminalq_cli::edgar_bulk::USAGE);
        } else {
            print_usage();
        }
        return;
    }
    if command == "edgar" {
        let exit_code = terminalq_cli::edgar_bulk::run_cli(&args[1..]);
        if exit_code != 0 {
            std::process::exit(exit_code);
        }
        return;
    }
    if command == "portfolio" {
        let exit_code = terminalq_cli::portfolio_import::run_cli(&args[1..]);
        if exit_code != 0 {
            std::process::exit(exit_code);
        }
        return;
    }
    if command == "admin" {
        let exit_code = terminalq_cli::privacy_admin::run_cli(&args[1..]);
        if exit_code != 0 {
            std::process::exit(exit_code);
        }
        return;
    }
    let flags = parse_flags(&args[1..]);
    let (home, mode, port, allowed_origin, accounts) = match flags {
        Ok(parsed) => parsed,
        Err(message) => {
            eprintln!("error: {message}");
            std::process::exit(2);
        }
    };
    if accounts && command != "setup" {
        eprintln!("error: --accounts is only valid for setup");
        std::process::exit(2);
    }
    if command == "setup" && port.is_some() {
        eprintln!("error: --port is only valid for start or diagnose");
        std::process::exit(2);
    }
    if command != "start" && allowed_origin.is_some() {
        eprintln!("error: --allowed-origin is only valid for start");
        std::process::exit(2);
    }
    match command {
        "setup" => {
            let config =
                match terminalq_cli::config::CliConfig::resolve_non_server(home, mode.as_deref()) {
                    Ok(config) => config,
                    Err(error) => {
                        eprintln!("error: {error}");
                        std::process::exit(2);
                    }
                };
            match terminalq_cli::setup::prepare(&config.app) {
                Ok(report) => {
                    let provisioned = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .map_err(|error| format!("cannot start setup runtime: {error}"))
                        .and_then(|runtime| {
                            runtime
                                .block_on(async {
                                    terminalq_cli::setup::provision_selected_store(&config.app)
                                        .await?;
                                    if accounts {
                                        terminalq_cli::setup::enroll_owner(&config.app).await?;
                                    }
                                    Ok::<_, std::io::Error>(())
                                })
                                .map_err(|error| error.to_string())
                        });
                    if let Err(error) = provisioned {
                        eprintln!("error: setup failed: {error}");
                        std::process::exit(1);
                    }
                    println!(
                        "setup complete: mode={} config_created={} existing_state_preserved={}",
                        report.mode.as_str(),
                        report.config_created,
                        report.existing_state_preserved
                    );
                }
                Err(error) => {
                    eprintln!("error: setup failed: {error}");
                    std::process::exit(1);
                }
            }
        }
        "start" => {
            let config = match terminalq_cli::config::CliConfig::resolve_start(
                home,
                mode.as_deref(),
                port.as_deref(),
                allowed_origin.as_deref(),
            ) {
                Ok(config) => config,
                Err(error) => {
                    eprintln!("error: {error}");
                    std::process::exit(2);
                }
            };
            if let Err(error) = terminalq_cli::start::run_blocking_with_allowed_origin(
                &config.app,
                &config.live,
                config.port,
                config.allowed_origin,
            ) {
                eprintln!("error: {error}");
                std::process::exit(1);
            }
        }
        "diagnose" => {
            let config = match terminalq_cli::config::CliConfig::resolve(
                home,
                mode.as_deref(),
                port.as_deref(),
            ) {
                Ok(config) => config,
                Err(error) => {
                    eprintln!("error: {error}");
                    std::process::exit(2);
                }
            };
            let report = terminalq_cli::diagnose::diagnose(&config.app, &config.live, config.port);
            for line in terminalq_cli::diagnose::format_report(&report) {
                println!("{line}");
            }
        }
        other => {
            eprintln!(
                "unknown command {other:?}; usage: tq <setup|start|diagnose|portfolio|edgar|admin>"
            );
            std::process::exit(2);
        }
    }
}

fn print_usage() {
    println!(
        "TerminalQ local lifecycle\n\nUsage:\n  tq setup [--home PATH] [--mode synthetic|live] [--accounts]\n  tq start [--home PATH] [--mode synthetic|live] [--port N] [--allowed-origin HTTPS_ORIGIN]\n  tq diagnose [--home PATH] [--mode synthetic|live] [--port N]\n  tq portfolio import --file PATH [--targets PATH] [--watchlist PATH] [--home PATH] [--mode live] [--idempotency-key KEY] [--vault-ref REF] [--json]\n  tq edgar sync-bulk (--archive PATH | --download) [--home PATH] [--mode live] [--cache-cap-bytes N] [--json]\n  tq admin rename-owner --home PATH --mode synthetic|live\n  tq admin demo catalog\n  tq admin migrate [--home PATH] [--mode synthetic|live] [--store PATH] [--check-only] [--json]\n  tq admin backup <create|verify|prune> [OPTIONS]\n  tq admin restore --backup PATH [--home PATH] [--mode synthetic|live] [--store PATH] [--journal PATH] [KEY_SOURCE] [--json]\n  tq --help\n\nDefaults:\n  mode: synthetic (deterministic, no external network; portfolio import requires live)\n  port: 7313 on 127.0.0.1 (use 0 for an ephemeral local port)\n  home: $TERMINALQ_HOME or ~/.terminalq-standalone\n\nUse setup --accounts to enroll a local owner. Enrolled workspaces use\nusername and password sign-in instead of a one-time launcher handoff.\n\nEnvironment overrides: TERMINALQ_HOME, TERMINALQ_MODE, TERMINALQ_PORT,\nTERMINALQ_ALLOWED_ORIGIN, TERMINALQ_BROWSER (browser launcher executable),\nTERMINALQ_LIVE_OPT_IN, TERMINALQ_LIVE_ENDPOINT, TERMINALQ_LIVE_ROUTER_KEY_FILE.\nExplicit --mode overrides TERMINALQ_MODE. Synthetic and live state live under separate home subdirectories."
    );
}

type ParsedFlags = (
    Option<std::path::PathBuf>,
    Option<String>,
    Option<String>,
    Option<String>,
    bool,
);

fn parse_flags(args: &[String]) -> Result<ParsedFlags, String> {
    let mut home = None;
    let mut mode = None;
    let mut port = None;
    let mut allowed_origin = None;
    let mut accounts = false;
    let mut index = 0;
    while index < args.len() {
        let flag = args[index].as_str();
        match flag {
            "--accounts" if !accounts => {
                accounts = true;
                index += 1;
                continue;
            }
            "--home" | "--mode" | "--port" | "--allowed-origin" => {
                let value = args.get(index + 1).cloned();
                let Some(value) = value else {
                    return Err(format!("missing value for {flag}"));
                };
                match flag {
                    "--home" => {
                        if value.trim().is_empty() {
                            return Err("empty value for --home".to_owned());
                        }
                        home = Some(std::path::PathBuf::from(value));
                    }
                    "--mode" => mode = Some(value),
                    "--port" => port = Some(value),
                    "--allowed-origin" => {
                        if value.trim().is_empty() {
                            return Err("empty value for --allowed-origin".to_owned());
                        }
                        allowed_origin = Some(value);
                    }
                    _ => {}
                }
            }
            other => return Err(format!("unknown option {other:?}")),
        }
        index += 2;
    }
    Ok((home, mode, port, allowed_origin, accounts))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::process::Command;

    #[test]
    fn startup_summary_links_all_foundation_crates() {
        assert_eq!(CRATE_NAME, "terminalq-cli");
        assert_eq!(BINARY_NAME, "tq");
        let summary = startup_summary();
        assert!(summary.contains("api=terminalq-api"));
        assert!(summary.contains("runtime=terminalq-runtime"));
        assert!(summary.contains("domain_model=1"));
        assert!(summary.contains(&format!(
            "store_schema={}",
            terminalq_store::STORE_SCHEMA_VERSION
        )));
        assert!(summary.contains("mode=synthetic"));
    }

    #[test]
    fn cli_crate_builds_the_tq_binary_target() {
        let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let output = Command::new("cargo")
            .args([
                "metadata",
                "--locked",
                "--offline",
                "--format-version",
                "1",
                "--no-deps",
                "--manifest-path",
            ])
            .arg(manifest_dir.join("Cargo.toml"))
            .output()
            .expect("cargo metadata must be runnable");
        assert!(
            output.status.success(),
            "cargo metadata failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let metadata: serde_json::Value =
            serde_json::from_slice(&output.stdout).expect("cargo metadata must emit valid JSON");
        let packages = metadata["packages"].as_array().expect("metadata packages");
        let package = packages
            .iter()
            .find(|package| package["name"] == CRATE_NAME)
            .expect("cli crate must be discovered by the workspace");
        let targets = package["targets"].as_array().expect("package targets");
        assert!(
            targets.iter().any(|target| {
                target["name"].as_str() == Some("tq")
                    && target["kind"]
                        .as_array()
                        .is_some_and(|kinds| kinds.iter().any(|kind| kind.as_str() == Some("bin")))
            }),
            "cli crate must expose the tq binary target"
        );
        assert!(
            manifest_dir.join("src/main.rs").is_file(),
            "cli binary source must exist at src/main.rs"
        );
    }

    #[test]
    fn invalid_or_missing_cli_target_fails_workspace_check() {
        let mut root = std::env::temp_dir();
        root.push(format!("tq-cli-invalid-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src")).expect("scratch crate directory");
        std::fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"invalid-cli-target-probe\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[[bin]]\nname = \"tq\"\npath = \"src/missing.rs\"\n",
        )
        .expect("scratch manifest");
        let output = Command::new("cargo")
            .args(["check", "--offline", "--manifest-path"])
            .arg(root.join("Cargo.toml"))
            .output()
            .expect("cargo check must be runnable");
        let failed = !output.status.success();
        let _ = std::fs::remove_dir_all(&root);
        assert!(
            failed,
            "a crate with a missing or invalid binary target must fail compilation, not silently skip"
        );
    }
}
