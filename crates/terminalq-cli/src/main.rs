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
    if matches!(command, "--help" | "-h" | "help") {
        print_usage();
        return;
    }
    let flags = parse_flags(&args[1..]);
    let (home, mode, port) = match flags {
        Ok(parsed) => parsed,
        Err(message) => {
            eprintln!("error: {message}");
            std::process::exit(2);
        }
    };
    if command == "setup" && port.is_some() {
        eprintln!("error: --port is only valid for start or diagnose");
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
            if let Err(error) =
                terminalq_cli::start::run_blocking(&config.app, &config.live, config.port)
            {
                eprintln!("error: {error}");
                std::process::exit(1);
            }
        }
        "diagnose" => {
            let config =
                match terminalq_cli::config::CliConfig::resolve_non_server(home, mode.as_deref()) {
                    Ok(config) => config,
                    Err(error) => {
                        eprintln!("error: {error}");
                        std::process::exit(2);
                    }
                };
            let port_for_diagnose = match port {
                Some(value) => match value.parse::<u16>() {
                    Ok(parsed) => parsed,
                    Err(_) => {
                        eprintln!("error: port must be an integer between 0 and 65535");
                        std::process::exit(2);
                    }
                },
                None => std::env::var("TERMINALQ_PORT")
                    .ok()
                    .and_then(|value| value.parse::<u16>().ok())
                    .unwrap_or(terminalq_cli::config::DEFAULT_PORT),
            };
            let report =
                terminalq_cli::diagnose::diagnose(&config.app, &config.live, port_for_diagnose);
            for line in terminalq_cli::diagnose::format_report(&report) {
                println!("{line}");
            }
        }
        other => {
            eprintln!("unknown command {other:?}; usage: tq <setup|start|diagnose>");
            std::process::exit(2);
        }
    }
}

fn print_usage() {
    println!(
        "TerminalQ local lifecycle\n\nUsage:\n  tq setup [--home PATH] [--mode synthetic|live]\n  tq start [--home PATH] [--mode synthetic|live] [--port N]\n  tq diagnose [--home PATH] [--mode synthetic|live] [--port N]\n  tq --help\n\nDefaults:\n  mode: synthetic (deterministic, no external network)\n  port: 7313 on 127.0.0.1 (use 0 for an ephemeral local port)\n  home: $TERMINALQ_HOME or ~/.terminalq-standalone\n\nEnvironment overrides: TERMINALQ_HOME, TERMINALQ_MODE, TERMINALQ_PORT,\nTERMINALQ_LIVE_OPT_IN, TERMINALQ_LIVE_ENDPOINT. Explicit --mode overrides\nTERMINALQ_MODE. Synthetic and live state live under separate home subdirectories."
    );
}

fn parse_flags(
    args: &[String],
) -> Result<(Option<std::path::PathBuf>, Option<String>, Option<String>), String> {
    let mut home = None;
    let mut mode = None;
    let mut port = None;
    let mut index = 0;
    while index < args.len() {
        let flag = args[index].as_str();
        let value = args
            .get(index + 1)
            .cloned()
            .ok_or_else(|| format!("missing value for {flag}"))?;
        match flag {
            "--home" => home = Some(std::path::PathBuf::from(value)),
            "--mode" => mode = Some(value),
            "--port" => port = Some(value),
            other => return Err(format!("unknown option {other:?}")),
        }
        index += 2;
    }
    Ok((home, mode, port))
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
        assert!(summary.contains("store_schema=1"));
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
