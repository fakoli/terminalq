//! TerminalQ domain crate: identity, ownership, rooms, authorization and ids.
//!
//! This crate is deliberately free of HTTP, browser-rendering and bot-harness
//! dependencies. It is discovered by the root Cargo workspace through the
//! `crates/*` glob, so adding or renaming a crate never requires editing the
//! workspace manifest.

#![forbid(unsafe_code)]

/// Domain model schema revision used to tag serialized domain records.
pub const DOMAIN_MODEL_VERSION: u32 = 1;

/// Short identifier of the domain crate used in diagnostics.
pub const CRATE_NAME: &str = "terminalq-domain";

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::process::Command;

    const DOMAIN_MANIFEST: &str = include_str!("../Cargo.toml");
    const WORKSPACE_MANIFEST: &str = include_str!("../../../Cargo.toml");

    /// The domain crate is pure model code. Its resolved dependency graph (via
    /// `cargo metadata`, which resolves manifest keys, workspace inheritance and
    /// package aliases) may contain only these serialization/error utilities.
    /// Any HTTP, browser-rendering, storage or bot-harness package is outside
    /// this allowlist and fails the test.
    const ALLOWED_DEPENDENCIES: &[&str] = &["chrono", "serde", "serde_json", "thiserror"];

    fn active_manifest_line(manifest: &str, line: &str) -> bool {
        manifest
            .lines()
            .map(|raw| {
                let mut quote: Option<char> = None;
                for (index, ch) in raw.char_indices() {
                    match quote {
                        Some(active) if ch == active => quote = None,
                        Some(_) => {}
                        None => {
                            if ch == '"' || ch == '\'' {
                                quote = Some(ch);
                            } else if ch == '#' {
                                return raw[..index].trim();
                            }
                        }
                    }
                }
                raw.trim()
            })
            .any(|candidate| candidate == line)
    }

    fn cargo_metadata() -> serde_json::Value {
        let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let output = Command::new("cargo")
            .args(["metadata", "--format-version", "1", "--no-deps"])
            .current_dir(manifest_dir)
            .output()
            .expect("cargo metadata must be runnable from the workspace");
        assert!(
            output.status.success(),
            "cargo metadata failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).expect("cargo metadata must emit valid JSON")
    }

    #[test]
    fn workspace_discovers_domain_crate_through_active_glob() {
        assert!(
            active_manifest_line(WORKSPACE_MANIFEST, "members = [\"crates/*\"]"),
            "workspace root must actively declare members = [\"crates/*\"] (not commented)"
        );
        assert!(
            active_manifest_line(WORKSPACE_MANIFEST, "resolver = \"3\""),
            "workspace root must declare its dependency resolver"
        );
        // Every crate target shares the workspace package metadata.
        for expected in [
            "version.workspace = true",
            "edition.workspace = true",
            "rust-version.workspace = true",
            "publish.workspace = true",
        ] {
            assert!(
                DOMAIN_MANIFEST.contains(expected),
                "domain crate must inherit {expected}"
            );
        }

        let metadata = cargo_metadata();
        let package = metadata["packages"]
            .as_array()
            .expect("metadata contains packages")
            .iter()
            .find(|package| package["name"] == CRATE_NAME)
            .expect("workspace discovery must include terminalq-domain");
        let package_id = package["id"].as_str().expect("workspace package has an id");
        let members = metadata["workspace_members"]
            .as_array()
            .expect("metadata contains workspace_members");
        assert!(
            members
                .iter()
                .any(|member| member.as_str() == Some(package_id)),
            "terminalq-domain must be a workspace member discovered by cargo"
        );
        let workspace_root = Path::new(
            metadata["workspace_root"]
                .as_str()
                .expect("metadata contains workspace_root"),
        );
        assert!(
            workspace_root
                .join("crates/terminalq-domain/Cargo.toml")
                .is_file(),
            "cargo must resolve the workspace root above the domain crate"
        );
        assert!(
            workspace_root
                != Path::new(env!("CARGO_MANIFEST_DIR"))
                    .parent()
                    .unwrap_or(workspace_root),
            "workspace root must be above the crates directory"
        );
    }

    #[test]
    fn resolved_dependencies_stay_within_pure_domain_allowlist() {
        let metadata = cargo_metadata();
        let package = metadata["packages"]
            .as_array()
            .expect("metadata contains packages")
            .iter()
            .find(|package| package["name"] == CRATE_NAME)
            .expect("terminalq-domain must be resolved");
        let dependencies = package["dependencies"]
            .as_array()
            .expect("metadata package contains resolved dependencies");
        for dependency in dependencies {
            let resolved_name = dependency["name"]
                .as_str()
                .expect("resolved dependency carries its real package name");
            assert!(
                ALLOWED_DEPENDENCIES.contains(&resolved_name),
                "terminalq-domain resolved dependency {resolved_name:?} is outside the pure-domain allowlist (no HTTP, browser-rendering or bot-harness crates)"
            );
        }
        // The domain crate must not declare runtime [dependencies] in its
        // manifest; only allowlisted dev-dependencies may appear.
        let runtime_dependencies = DOMAIN_MANIFEST
            .split("\n[dependencies]")
            .nth(1)
            .map(|section| section.split("\n[").next().unwrap_or("").trim())
            .unwrap_or("");
        assert!(
            runtime_dependencies.is_empty(),
            "domain crate must not declare runtime [dependencies]; resolved graph is allowlisted"
        );
    }

    #[test]
    fn domain_version_is_stable() {
        assert_eq!(CRATE_NAME, "terminalq-domain");
        assert_eq!(DOMAIN_MODEL_VERSION, 1);
    }
}
