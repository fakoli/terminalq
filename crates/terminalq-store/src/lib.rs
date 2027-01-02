//! TerminalQ store crate skeleton.
//!
//! The durable store owns SQLite WAL persistence, migrations and the atomic
//! event log. This foundation crate exposes its identity and startup version
//! and is discovered by the workspace `crates/*` glob.

#![forbid(unsafe_code)]

pub mod approvals;
pub mod bot_runs;
pub mod deletion_journal;
pub mod disclosures;
pub mod dispatch;
pub mod document_search;
pub mod documents;
pub mod encrypted_backup;
pub mod events;
pub mod idempotency;
pub mod membership;
pub mod memory_lifecycle;
pub mod memory_store;
pub mod messages;
pub mod migrations;
pub mod preferences;
pub mod provision;
pub mod room_lifecycle;
pub mod run_recovery;
pub mod runtime_audit;
pub mod runtime_bots;
pub mod search_pins;
pub mod service_bindings;
pub mod startup;
pub mod thesis_journal;
pub mod tool_calls;
pub mod turns;
pub mod tx;
pub mod user_room_state;

use std::time::Duration;

/// Short identifier of the store crate used in diagnostics.
pub const CRATE_NAME: &str = "terminalq-store";

/// Store schema revision expected by this build.
pub const STORE_SCHEMA_VERSION: u32 = 11;

/// Shared SQLite busy-wait timeout applied to all store pools so concurrent
/// writers wait cleanly for the write lock instead of failing immediately with
/// `SQLITE_BUSY` (`database is locked`).
pub const SQLITE_BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// Canonical initial monotonic `revocation_epoch` for a principal with no
/// `privacy_policy_epochs` row yet, matching `DEFAULT 1 CHECK (revocation_epoch >= 1)`.
pub const INITIAL_REVOCATION_EPOCH: u64 = 1;

/// Startup probe used by lifecycle commands and the readiness report.
pub const fn startup_ready() -> bool {
    STORE_SCHEMA_VERSION >= 1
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
    fn startup_reports_store_readiness() {
        assert_eq!(CRATE_NAME, "terminalq-store");
        assert_eq!(STORE_SCHEMA_VERSION, 11);
        assert!(startup_ready());
    }

    #[test]
    fn store_crate_is_an_independent_workspace_library() {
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
            .expect("store crate must be discovered by the workspace");
        let targets = package["targets"].as_array().expect("package targets");
        assert!(
            targets.iter().any(|target| {
                target["kind"]
                    .as_array()
                    .is_some_and(|kinds| kinds.iter().any(|kind| kind.as_str() == Some("lib")))
            }),
            "store crate must expose a library target"
        );
        assert!(
            manifest_dir.join("src/lib.rs").is_file(),
            "store library source must exist at src/lib.rs"
        );
        let members = metadata["workspace_members"]
            .as_array()
            .expect("workspace members");
        let id = package["id"].as_str().expect("package id");
        assert!(
            members.iter().any(|member| member.as_str() == Some(id)),
            "store crate must be a workspace member"
        );
    }

    #[test]
    fn invalid_or_missing_crate_target_fails_workspace_check() {
        let mut root = std::env::temp_dir();
        root.push(format!("tq-store-invalid-{}", std::process::id()));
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
