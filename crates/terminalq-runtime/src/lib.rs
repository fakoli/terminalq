//! TerminalQ runtime crate skeleton.
//!
//! The runtime owns local lifecycle supervision, mode selection and the
//! deterministic synthetic clock, identifier and scripted adapter seams. This
//! foundation crate exposes its identity for diagnostics and discovery.

#![forbid(unsafe_code)]

pub mod adapters;
pub mod approval_resume;
pub mod auth_cache;
pub mod clock;
pub mod context;
pub mod credential_broker;
pub mod execution;
pub mod fixture;
pub mod handoffs;
pub mod harness;
pub mod ids;
pub mod night_wire;
pub mod night_wire_desk;
pub mod night_wire_mandate;
pub mod os_keyring;
pub mod rebrief;
pub mod research_workflows;
pub mod revocation_bus;
pub mod scheduler;
pub mod submission;
pub mod synthetic;
pub mod synthetic_vault;
pub mod tools;

/// Short identifier of the runtime crate used in diagnostics.
pub const CRATE_NAME: &str = "terminalq-runtime";

/// Default operating mode used at startup: deterministic synthetic mode.
pub const DEFAULT_MODE: &str = "synthetic";

/// Startup probe used by lifecycle commands and the readiness report.
pub const fn startup_ready() -> bool {
    !DEFAULT_MODE.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::process::Command;

    fn cargo_metadata_manifest(manifest_path: &Path) -> std::process::Output {
        Command::new("cargo")
            .args([
                "metadata",
                "--format-version",
                "1",
                "--no-deps",
                "--manifest-path",
            ])
            .arg(manifest_path)
            .output()
            .expect("cargo metadata must be runnable")
    }

    #[test]
    fn startup_defaults_to_synthetic_mode() {
        assert_eq!(CRATE_NAME, "terminalq-runtime");
        assert_eq!(DEFAULT_MODE, "synthetic");
        assert!(startup_ready());
    }

    #[test]
    fn runtime_crate_is_an_independent_workspace_library() {
        let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let output = cargo_metadata_manifest(&manifest_dir.join("Cargo.toml"));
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
            .expect("runtime crate must be discovered by the workspace");
        let targets = package["targets"].as_array().expect("package targets");
        assert!(
            targets.iter().any(|target| {
                target["kind"]
                    .as_array()
                    .is_some_and(|kinds| kinds.iter().any(|kind| kind.as_str() == Some("lib")))
            }),
            "runtime crate must expose a library target"
        );
        assert!(
            manifest_dir.join("src/lib.rs").is_file(),
            "runtime library source must exist at src/lib.rs"
        );
        let members = metadata["workspace_members"]
            .as_array()
            .expect("workspace members");
        let id = package["id"].as_str().expect("package id");
        assert!(
            members.iter().any(|member| member.as_str() == Some(id)),
            "runtime crate must be a workspace member"
        );
    }

    #[test]
    fn invalid_or_missing_crate_target_fails_workspace_check() {
        let mut root = std::env::temp_dir();
        root.push(format!("tq-runtime-invalid-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src")).expect("scratch crate directory");
        std::fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"invalid-target-probe\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[lib]\npath = \"src/missing.rs\"\n",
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
            "a crate with a missing or invalid library target must fail the workspace target check"
        );
    }
}
