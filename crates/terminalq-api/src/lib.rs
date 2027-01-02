//! TerminalQ Axum API crate skeleton.
//!
//! The API crate links the pure domain model, durable store and runtime
//! adapters behind the local REST/SSE contract. This foundation skeleton
//! exposes identity metadata and an empty Axum router; lifecycle and
//! authentication behavior are added in later tasks.

#![forbid(unsafe_code)]

mod account_policy;
mod account_routes;
pub mod accounts;
pub mod auth;
pub mod bot_egress;
pub mod bot_extensions_routes;
pub mod bot_extensions_store;
pub mod bot_heartbeat;
pub mod bot_tools_live;
pub mod catalysts_api;
pub mod chart_snapshot;
pub mod compiled_brief;
pub mod config;
pub mod documents_api;
pub mod errors;
pub mod health;
pub mod heartbeat_catalysts;
pub mod live_night_wire;
pub mod live_portfolio;
pub mod live_starter_seed;
pub mod market_compare;
mod market_history;
pub mod market_ticker;
pub mod mcp_bridge;
mod member_access;
pub mod memory_routes;
pub mod night_wire_mandate;
pub mod policy_guard;
pub mod portfolio_positions;
pub mod privacy_lifecycle_routes;
pub mod research_workflows_api;
pub mod rooms_lifecycle;
pub mod rooms_membership;
pub mod rooms_messages;
pub mod rooms_search_pins;
pub mod rooms_state;
pub mod rooms_turns;
pub mod router_access;
pub mod routes;
pub mod runtime_approval_routes;
pub mod runtime_routes;
pub mod runtime_wiring;
pub mod server;
pub mod services_disclosure_routes;
pub mod sse;
pub mod submission;
pub mod thesis_api;
pub mod voice_routes;

use axum::Router;
use terminalq_domain::{CRATE_NAME as DOMAIN_CRATE_NAME, DOMAIN_MODEL_VERSION};
use terminalq_runtime::{CRATE_NAME as RUNTIME_CRATE_NAME, DEFAULT_MODE};
use terminalq_store::{CRATE_NAME as STORE_CRATE_NAME, STORE_SCHEMA_VERSION};

/// Short identifier of the API crate used in diagnostics.
pub const CRATE_NAME: &str = "terminalq-api";

/// Active REST and SSE interface family served by this crate.
pub const API_SURFACE: &str = "/api/v1";

/// Cross-crate startup identity rendered by diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartupIdentity {
    pub domain_model_version: u32,
    pub store_schema_version: u32,
    pub default_mode: &'static str,
}

/// Reports crate wiring for startup diagnostics without exposing secrets.
pub const fn startup_identity() -> StartupIdentity {
    StartupIdentity {
        domain_model_version: DOMAIN_MODEL_VERSION,
        store_schema_version: STORE_SCHEMA_VERSION,
        default_mode: DEFAULT_MODE,
    }
}

/// Builds the empty API router; routes are registered by later foundation tasks.
pub fn router() -> Router {
    Router::new()
}

/// Builds the combined PRD-13 compare, yield-curve, and owner-only portfolio
/// positions router ready to be merged into the live server router.
pub fn quant_and_portfolio_router(
    compare_state: market_compare::MarketCompareRoutesState,
    portfolio_state: portfolio_positions::PortfolioPositionsRoutesState,
) -> Router {
    Router::new()
        .merge(market_compare::router(compare_state))
        .merge(portfolio_positions::router(portfolio_state))
}

/// Lists linked crate identifiers for diagnostics.
pub const fn linked_crates() -> [&'static str; 4] {
    [
        DOMAIN_CRATE_NAME,
        STORE_CRATE_NAME,
        RUNTIME_CRATE_NAME,
        CRATE_NAME,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::process::Command;

    #[test]
    fn startup_identity_links_domain_store_and_runtime() {
        assert_eq!(CRATE_NAME, "terminalq-api");
        assert_eq!(API_SURFACE, "/api/v1");
        let identity = startup_identity();
        assert_eq!(identity.domain_model_version, 1);
        assert_eq!(identity.store_schema_version, STORE_SCHEMA_VERSION);
        assert_eq!(identity.default_mode, "synthetic");
        assert_eq!(
            linked_crates(),
            [
                "terminalq-domain",
                "terminalq-store",
                "terminalq-runtime",
                "terminalq-api"
            ]
        );
    }

    #[tokio::test]
    async fn router_skeleton_is_constructible() {
        let router = router();
        let _ = router;
    }

    #[test]
    fn api_crate_is_a_workspace_library_with_declared_links() {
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
            .expect("api crate must be discovered by the workspace");
        let targets = package["targets"].as_array().expect("package targets");
        assert!(
            targets.iter().any(|target| {
                target["kind"]
                    .as_array()
                    .is_some_and(|kinds| kinds.iter().any(|kind| kind.as_str() == Some("lib")))
            }),
            "api crate must expose a library target"
        );
        let dependencies = package["dependencies"]
            .as_array()
            .expect("package dependencies");
        for expected in ["terminalq-domain", "terminalq-store", "terminalq-runtime"] {
            assert!(
                dependencies
                    .iter()
                    .any(|dependency| dependency["name"] == expected),
                "api crate must declare dependency on {expected}"
            );
        }
    }

    #[test]
    fn invalid_or_missing_api_target_fails_workspace_check() {
        let mut root = std::env::temp_dir();
        root.push(format!("tq-api-invalid-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src")).expect("scratch crate directory");
        std::fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"invalid-api-target-probe\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[lib]\npath = \"src/missing.rs\"\n",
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
            "a crate with a missing or invalid library target must fail compilation, not silently skip"
        );
    }
}
