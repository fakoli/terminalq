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

    /// Pure-domain allowlist applied to the full resolved dependency closure
    /// (members plus transitive packages). Any HTTP, browser-rendering,
    /// storage or bot-harness package is outside this allowlist and fails.
    const ALLOWED_RESOLVED_PACKAGES: &[&str] = &[
        "terminalq-domain",
        "serde",
        "serde_derive",
        "serde_json",
        "serde_core",
        "memchr",
        "itoa",
        "zmij",
        "chrono",
        "num-traits",
        "autocfg",
        "thiserror",
        "thiserror-impl",
        "proc-macro2",
        "quote",
        "syn",
        "unicode-ident",
    ];

    const APPROVED_CUSTOM_BUILD_PACKAGES: &[&str] = &[
        "proc-macro2",
        "quote",
        "syn",
        "serde_derive",
        "serde",
        "serde_json",
        "serde_core",
        "chrono",
        "zmij",
        "memchr",
        "itoa",
        "num-traits",
    ];

    fn stripped_manifest(manifest: &str) -> String {
        let mut out = String::new();
        for raw in manifest.lines() {
            let mut quote: Option<char> = None;
            let mut kept = String::new();
            for ch in raw.chars() {
                match quote {
                    Some(active) if ch == active => {
                        quote = None;
                        kept.push(ch);
                    }
                    Some(_) => kept.push(ch),
                    None if ch == '"' || ch == '\'' => {
                        quote = Some(ch);
                        kept.push(ch);
                    }
                    None if ch == '#' => break,
                    None => kept.push(ch),
                }
            }
            out.push_str(kept.trim());
            out.push(' ');
        }
        out.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    fn manifest_section_lines(manifest: &str, section_header: &str) -> Vec<String> {
        let mut current = String::new();
        let mut lines = Vec::new();
        for raw in manifest.lines() {
            let mut quote: Option<char> = None;
            let mut kept = String::new();
            for ch in raw.chars() {
                match quote {
                    Some(active) if ch == active => {
                        quote = None;
                        kept.push(ch);
                    }
                    Some(_) => kept.push(ch),
                    None if ch == '"' || ch == '\'' => {
                        quote = Some(ch);
                        kept.push(ch);
                    }
                    None if ch == '#' => break,
                    None => kept.push(ch),
                }
            }
            let trimmed = kept.trim();
            if trimmed.is_empty() {
                continue;
            }
            if trimmed.starts_with('[') && trimmed.ends_with(']') {
                current = trimmed.to_string();
            } else if current == section_header {
                let collapsed = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
                lines.push(collapsed);
            }
        }
        lines
    }

    fn cargo_tree_packages() -> Vec<String> {
        let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let output = Command::new("cargo")
            .args([
                "tree",
                "--locked",
                "--offline",
                "-p",
                CRATE_NAME,
                "--edges",
                "all",
                "--target",
                "all",
                "--all-features",
                "--prefix",
                "none",
            ])
            .current_dir(manifest_dir)
            .output()
            .expect("cargo tree must be runnable from the workspace");
        assert!(
            output.status.success(),
            "cargo tree failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let mut packages: Vec<String> = String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter(|line| !line.contains("feature \""))
            .filter_map(|line| line.split_whitespace().next())
            .map(str::to_string)
            .filter(|token| !token.starts_with('['))
            .collect();
        packages.sort();
        packages.dedup();
        packages
    }

    fn cargo_metadata() -> serde_json::Value {
        let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let output = Command::new("cargo")
            .args(["metadata", "--format-version", "1", "--locked", "--offline"])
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
        let cleaned_workspace = stripped_manifest(WORKSPACE_MANIFEST);
        assert!(
            cleaned_workspace.contains("resolver = \"3\""),
            "workspace root must declare its dependency resolver"
        );
        assert!(
            manifest_section_lines(WORKSPACE_MANIFEST, "[workspace.lints.rust]")
                .iter()
                .any(|line| line == "unsafe_code = \"forbid\""),
            "workspace [workspace.lints.rust] must bind unsafe_code = \"forbid\""
        );
        assert!(
            manifest_section_lines(DOMAIN_MANIFEST, "[lints]")
                .iter()
                .any(|line| line == "workspace = true"),
            "domain crate must inherit workspace lints via [lints] workspace = true"
        );
        assert!(
            manifest_section_lines(DOMAIN_MANIFEST, "[package]")
                .iter()
                .any(|line| line == "build = false"),
            "domain crate must disable build-script auto-discovery with build = false"
        );
        let members_index = {
            let needle = "members = [";
            let mut search_from = 0usize;
            let mut found = None;
            while let Some(offset) = cleaned_workspace[search_from..].find(needle) {
                let index = search_from + offset;
                let boundary = cleaned_workspace[..index]
                    .chars()
                    .last()
                    .is_none_or(|ch| ch.is_whitespace());
                if boundary {
                    found = Some(index);
                    break;
                }
                search_from = index + needle.len();
            }
            found.expect("workspace root must declare workspace.members = [ ... ]")
        };
        let members_tail = &cleaned_workspace[members_index..];
        let close_index = members_tail
            .find(']')
            .expect("workspace members array must close");
        let members_body = &members_tail[..close_index];
        assert!(
            members_body.contains("\"crates/*\""),
            "workspace root must actively include the crates/* glob (not only explicit members)"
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
        let packages = metadata["packages"]
            .as_array()
            .expect("metadata contains packages");
        let package = packages
            .iter()
            .find(|package| package["name"] == CRATE_NAME)
            .expect("terminalq-domain must be resolved");
        let dependencies = package["dependencies"]
            .as_array()
            .expect("metadata package contains resolved dependencies");
        let root_targets = package["targets"]
            .as_array()
            .expect("domain package carries targets");
        assert!(
            root_targets.iter().all(|target| {
                target["kind"].as_array().is_some_and(|kinds| {
                    kinds
                        .iter()
                        .all(|kind| kind.as_str() != Some("custom-build"))
                })
            }),
            "terminalq-domain must not define a build script target"
        );
        for dependency in dependencies {
            let resolved_name = dependency["name"]
                .as_str()
                .expect("resolved dependency carries its real package name");
            assert!(
                ALLOWED_RESOLVED_PACKAGES.contains(&resolved_name),
                "terminalq-domain dependency {resolved_name:?} is outside the pure-domain allowlist"
            );
            assert_ne!(
                dependency["kind"].as_str(),
                Some("build"),
                "terminalq-domain dependency {resolved_name:?} must not be a build dependency (build scripts execute before tests)"
            );
        }
        // Validate the complete resolved closure from `cargo tree` (all edge
        // kinds, features expanded): transitive dependencies of allowed packages
        // must stay pure too.
        let closure = cargo_tree_packages();
        assert!(
            closure.iter().any(|name| name == CRATE_NAME),
            "resolved closure must contain terminalq-domain"
        );
        for resolved_name in &closure {
            assert!(
                ALLOWED_RESOLVED_PACKAGES.contains(&resolved_name.as_str()),
                "terminalq-domain resolved closure contains {resolved_name:?}, which is outside the pure-domain allowlist (no HTTP, browser-rendering, storage or bot-harness crates)"
            );
            if resolved_name != CRATE_NAME {
                // Every closure package must come from the registry (not a path
                // or git override) and must not run a custom build script.
                let candidates: Vec<_> = packages
                    .iter()
                    .filter(|package| package["name"].as_str() == Some(resolved_name.as_str()))
                    .collect();
                for candidate in candidates {
                    let source = candidate["source"].as_str().unwrap_or("");
                    assert!(
                        source.starts_with("registry+"),
                        "closure package {resolved_name:?} must be a registry package (found source {source:?})"
                    );
                    let targets = candidate["targets"]
                        .as_array()
                        .expect("package carries targets");
                    let has_custom_build = targets.iter().any(|target| {
                        target["kind"].as_array().is_some_and(|kinds| {
                            kinds
                                .iter()
                                .any(|kind| kind.as_str() == Some("custom-build"))
                        })
                    });
                    if has_custom_build {
                        assert!(
                            APPROVED_CUSTOM_BUILD_PACKAGES.contains(&resolved_name.as_str()),
                            "closure package {resolved_name:?} carries a custom build script that is not explicitly approved"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn domain_version_is_stable() {
        assert_eq!(CRATE_NAME, "terminalq-domain");
        assert_eq!(DOMAIN_MODEL_VERSION, 1);
    }
}
