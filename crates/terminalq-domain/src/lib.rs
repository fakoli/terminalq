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

    const DOMAIN_MANIFEST: &str = include_str!("../Cargo.toml");
    const WORKSPACE_MANIFEST: &str = include_str!("../../../Cargo.toml");

    /// Dependencies that would couple the domain crate to HTTP, browser
    /// rendering or a bot harness. The domain crate must not declare any.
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
        let dependency_section = DOMAIN_MANIFEST
            .split("[dependencies]")
            .nth(1)
            .unwrap_or_else(|| panic!("domain manifest must declare a [dependencies] section"));
        for line in dependency_section.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if trimmed.starts_with('[') {
                break;
            }
            let name = trimmed
                .split('=')
                .next()
                .unwrap_or("")
                .trim()
                .trim_matches('"')
                .to_ascii_lowercase();
            assert!(!name.is_empty(), "malformed dependency line: {trimmed}");
            for forbidden in FORBIDDEN_DEPENDENCIES {
                assert!(
                    name != *forbidden && !name.starts_with(&format!("{forbidden}-")),
                    "domain crate must not depend on {forbidden} (found {name})"
                );
            }
        }
    }

    #[test]
    fn domain_version_is_stable() {
        assert_eq!(CRATE_NAME, "terminalq-domain");
        assert_eq!(DOMAIN_MODEL_VERSION, 1);
    }
}
