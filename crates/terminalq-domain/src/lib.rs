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
    use std::collections::BTreeSet;

    const DOMAIN_MANIFEST: &str = include_str!("../Cargo.toml");
    const WORKSPACE_MANIFEST: &str = include_str!("../../../Cargo.toml");

    /// Dependencies that would couple the domain crate to HTTP, browser
    /// rendering or a bot harness. The domain crate must not declare any,
    /// directly, under any dependency table, or through a package alias.
    const FORBIDDEN_DEPENDENCIES: &[&str] = &[
        "axum",
        "hyper",
        "http",
        "http-body",
        "http-body-util",
        "reqwest",
        "tower",
        "tower-http",
        "tokio",
        "tauri",
        "gpui",
        "webkit",
        "webkit2gtk",
        "wry",
        "wasm-bindgen",
        "leptos",
        "yew",
        "egui",
        "sqlx",
        "rusqlite",
        "sqlite",
    ];

    fn forbidden_match(name: &str) -> bool {
        let lowered = name.trim().trim_matches('"').to_ascii_lowercase();
        FORBIDDEN_DEPENDENCIES.iter().any(|forbidden| {
            lowered == *forbidden || lowered.starts_with(&format!("{forbidden}-"))
        })
    }

    /// Extract every declared dependency name from a Cargo manifest, covering
    /// `[dependencies]`, `[dev-dependencies]`, `[build-dependencies]`,
    /// target-specific `[...dependencies]` tables, `[dependencies.<name>]`
    /// tables, dotted keys (`axum.workspace = true`) and `package = "<name>"`
    /// aliases.
    fn declared_dependencies(manifest: &str) -> Vec<String> {
        let mut declared = Vec::new();
        let mut section = String::new();
        let mut in_dependencies_table = false;

        for raw_line in manifest.lines() {
            let line = strip_comment(raw_line).trim();
            if line.is_empty() {
                continue;
            }
            if let Some(header) = line.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')) {
                section = header.trim().to_string();
                in_dependencies_table = section == "dependencies"
                    || section == "dev-dependencies"
                    || section == "build-dependencies"
                    || section.ends_with(".dependencies")
                    || section.ends_with(".dev-dependencies")
                    || section.ends_with(".build-dependencies");
                let mut table_dependency: Option<String> = None;
                for prefix in [
                    "dependencies.",
                    "dev-dependencies.",
                    "build-dependencies.",
                ] {
                    if let Some(name) = section.strip_prefix(prefix) {
                        table_dependency = Some(name.trim().to_string());
                        break;
                    }
                    let nested = format!(".{prefix}");
                    if let Some(name) = section.strip_prefix(&nested) {
                        table_dependency = Some(name.trim().to_string());
                        break;
                    }
                }
                if let Some(name) = &table_dependency {
                    declared.push(name.clone());
                }
                continue;
            }
            if !in_dependencies_table {
                continue;
            }
            // Dependency assignment line.
            if let Some((lhs, rhs)) = line.split_once('=') {
                let key = lhs.trim().trim_matches('"').to_string();
                let name = key.split('.').next().unwrap_or("").trim().to_string();
                if !name.is_empty() {
                    declared.push(name);
                }
                // Inline tables may alias the real package: `x = { package = "axum" }`.
                if let Some(alias) = extract_package_alias(rhs) {
                    declared.push(alias);
                }
            }
        }
        declared
    }

    fn strip_comment(line: &str) -> &str {
        // Manifests here use simple `#` comments without embedded `#` in strings.
        match line.find('#') {
            Some(index) => &line[..index],
            None => line,
        }
    }

    fn extract_package_alias(value: &str) -> Option<String> {
        let trimmed = value.trim();
        let without_braces = trimmed.strip_prefix('{')?.strip_suffix('}')?;
        for entry in without_braces.split(',') {
            let (key, val) = entry.split_once('=')?;
            if key.trim() == "package" {
                return Some(val.trim().trim_matches('"').to_string());
            }
        }
        None
    }

    #[test]
    fn workspace_discovers_domain_crate_through_glob() {
        assert!(
            WORKSPACE_MANIFEST.contains("members = [\"crates/*\"]"),
            "workspace root must discover crates through the crates/* glob"
        );
        assert!(
            WORKSPACE_MANIFEST.contains("resolver = \"3\""),
            "workspace root must declare its dependency resolver"
        );
        // Every crate target shares the workspace package metadata.
        assert!(DOMAIN_MANIFEST.contains("version.workspace = true"));
        assert!(DOMAIN_MANIFEST.contains("edition.workspace = true"));
    }

    #[test]
    fn domain_crate_has_no_http_browser_or_harness_dependency() {
        let declared: BTreeSet<String> = declared_dependencies(DOMAIN_MANIFEST)
            .into_iter()
            .map(|name| name.to_ascii_lowercase())
            .collect();
        for name in &declared {
            assert!(
                !forbidden_match(name),
                "domain crate must not depend on {name} (HTTP, browser rendering or bot harness)"
            );
        }
    }

    #[test]
    fn dependency_scanner_detects_bypass_attempts() {
        let synthetic_manifest = r#"
[package]
name = "x"

[dependencies]
safe = "1"

[dev-dependencies]
hyper = "1"

[build-dependencies]
aliased = { package = "axum", version = "0.8" }

[target.'cfg(unix)'.dependencies]
tokio.workspace = true

[dependencies.reqwest]
features = []
"#;
        let declared: BTreeSet<String> = declared_dependencies(synthetic_manifest)
            .into_iter()
            .map(|name| name.to_ascii_lowercase())
            .collect();
        for forbidden in ["hyper", "axum", "tokio", "reqwest"] {
            assert!(
                declared.contains(forbidden),
                "scanner must detect {forbidden} regardless of dependency table or alias"
            );
        }
    }

    #[test]
    fn domain_version_is_stable() {
        assert_eq!(CRATE_NAME, "terminalq-domain");
        assert_eq!(DOMAIN_MODEL_VERSION, 1);
    }
}
