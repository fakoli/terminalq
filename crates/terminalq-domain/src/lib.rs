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

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum DependencyTable {
        /// `[dependencies]`, `[dev-dependencies]`, `[build-dependencies]` or a
        /// target-qualified equivalent whose entries are dependency keys.
        List,
        /// `[dependencies.<name>]` subtable whose body may declare `package`.
        Subtable,
    }

    /// Extract every declared dependency name from a Cargo manifest, covering
    /// `[dependencies]`, `[dev-dependencies]`, `[build-dependencies]`,
    /// target-qualified variants, `[dependencies.<name>]` subtables, dotted
    /// keys (`axum.workspace = true`, `alias.package = "axum"`) and inline-table
    /// package aliases (even when other inline values contain commas).
    fn declared_dependencies(manifest: &str) -> Vec<String> {
        let mut declared = Vec::new();
        let mut current_table: Option<DependencyTable> = None;

        for raw_line in manifest.lines() {
            let line = strip_comment(raw_line).trim();
            if line.is_empty() {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                let header = line[1..line.len() - 1].trim();
                let segments = header_segments(header);
                let dependency_index = segments.iter().position(|segment| {
                    matches!(
                        segment.as_str(),
                        "dependencies" | "dev-dependencies" | "build-dependencies"
                    )
                });
                current_table = match dependency_index {
                    Some(index) if segments.len() == index + 1 => Some(DependencyTable::List),
                    Some(index) if segments.len() == index + 2 => {
                        declared.push(segments[index + 1].clone());
                        Some(DependencyTable::Subtable)
                    }
                    _ => None,
                };
                continue;
            }

            let Some(table) = current_table else {
                continue;
            };
            let Some((lhs, rhs)) = split_assignment(line) else {
                continue;
            };
            match table {
                DependencyTable::List => {
                    let parts = dotted_key_parts(lhs);
                    if let Some(name) = parts.first() {
                        if !name.is_empty() {
                            declared.push(name.clone());
                        }
                    }
                    if parts.len() >= 2 && parts[1] == "package" {
                        declared.push(unquote(rhs.trim()));
                    }
                    if let Some(alias) = inline_table_package(rhs) {
                        declared.push(alias);
                    }
                }
                DependencyTable::Subtable => {
                    if unquote(lhs.trim()) == "package" {
                        declared.push(unquote(rhs.trim()));
                    }
                }
            }
        }
        declared
    }

    fn strip_comment(line: &str) -> &str {
        let mut quote: Option<char> = None;
        for (index, ch) in line.char_indices() {
            match quote {
                Some(active) => {
                    if ch == active {
                        quote = None;
                    }
                }
                None => {
                    if ch == '"' || ch == '\'' {
                        quote = Some(ch);
                    } else if ch == '#' {
                        return &line[..index];
                    }
                }
            }
        }
        line
    }

    fn unquote(value: &str) -> String {
        value.trim().trim_matches('"').trim_matches('\'').to_string()
    }

    /// Split a TOML table header into dotted segments, respecting quoted
    /// segments (target `cfg(...)` expressions may contain dots).
    fn header_segments(header: &str) -> Vec<String> {
        split_dotted(header)
            .into_iter()
            .map(|segment| unquote(&segment))
            .collect()
    }

    fn dotted_key_parts(key: &str) -> Vec<String> {
        split_dotted(key)
            .into_iter()
            .map(|part| unquote(&part))
            .collect()
    }

    fn split_dotted(input: &str) -> Vec<String> {
        let mut segments = Vec::new();
        let mut current = String::new();
        let mut quote: Option<char> = None;
        for ch in input.chars() {
            match quote {
                Some(active) => {
                    current.push(ch);
                    if ch == active {
                        quote = None;
                    }
                }
                None if ch == '"' || ch == '\'' => {
                    quote = Some(ch);
                    current.push(ch);
                }
                None if ch == '.' => {
                    segments.push(current.trim().to_string());
                    current.clear();
                }
                None => current.push(ch),
            }
        }
        segments.push(current.trim().to_string());
        segments
    }

    fn split_assignment(line: &str) -> Option<(&str, &str)> {
        let mut quote: Option<char> = None;
        for (index, ch) in line.char_indices() {
            match quote {
                Some(active) => {
                    if ch == active {
                        quote = None;
                    }
                }
                None => {
                    if ch == '"' || ch == '\'' {
                        quote = Some(ch);
                    } else if ch == '=' {
                        return Some((&line[..index], &line[index + 1..]));
                    }
                }
            }
        }
        None
    }

    /// Split a comma-separated inline table body at top level, respecting
    /// quoted strings and nested `[]`/`{}` values, so `features = ["a", "b"]`
    /// does not terminate the segment early.
    fn split_top_level(input: &str, delimiter: char) -> Vec<String> {
        let mut segments = Vec::new();
        let mut current = String::new();
        let mut quote: Option<char> = None;
        let mut depth = 0usize;
        for ch in input.chars() {
            match quote {
                Some(active) => {
                    current.push(ch);
                    if ch == active {
                        quote = None;
                    }
                }
                None => match ch {
                    '"' | '\'' => {
                        quote = Some(ch);
                        current.push(ch);
                    }
                    '[' | '{' => {
                        depth += 1;
                        current.push(ch);
                    }
                    ']' | '}' => {
                        depth = depth.saturating_sub(1);
                        current.push(ch);
                    }
                    _ if ch == delimiter && depth == 0 => {
                        segments.push(current.trim().to_string());
                        current.clear();
                    }
                    _ => current.push(ch),
                },
            }
        }
        if !current.trim().is_empty() {
            segments.push(current.trim().to_string());
        }
        segments
    }

    fn inline_table_package(value: &str) -> Option<String> {
        let trimmed = value.trim();
        let inner = trimmed.strip_prefix('{')?.strip_suffix('}')?;
        for entry in split_top_level(inner, ',') {
            let (key, val) = split_assignment(&entry)?;
            if unquote(key.trim()) == "package" {
                return Some(unquote(val.trim()));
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
alias.package = "axum"
combo = { features = ["a", "b"], package = "tokio" }

[dev-dependencies]
hyper = "1"

[build-dependencies]
aliased = { package = "reqwest", version = "0.12" }

[target.'cfg(unix)'.dependencies]
tower.workspace = true

[target.'cfg(target_os = "linux")'.dependencies.sqlx]
package = "sqlx"

[dependencies.rusqlite]
package = "rusqlite"

[dependencies.leptos]
features = []
"#;
        let declared: BTreeSet<String> = declared_dependencies(synthetic_manifest)
            .into_iter()
            .map(|name| name.to_ascii_lowercase())
            .collect();
        for forbidden in [
            "axum", "tokio", "hyper", "reqwest", "tower", "sqlx", "rusqlite", "leptos",
        ] {
            assert!(
                declared.contains(forbidden),
                "scanner must detect {forbidden} regardless of dependency table or alias"
            );
        }
        assert!(
            declared.contains("safe"),
            "scanner must retain allowed dependency names"
        );
    }

    #[test]
    fn domain_version_is_stable() {
        assert_eq!(CRATE_NAME, "terminalq-domain");
        assert_eq!(DOMAIN_MODEL_VERSION, 1);
    }
}
