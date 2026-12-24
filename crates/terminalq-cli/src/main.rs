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
    println!("{}", startup_summary());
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
