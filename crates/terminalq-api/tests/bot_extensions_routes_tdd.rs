//! Authenticated HTTP contract tests for `/api/v1/catalog`, `/api/v1/bot-loadouts`,
//! `/api/v1/bots/{bot_id}/loadout`, and `/api/v1/bots/{bot_id}/heartbeat/pulse`.

#![forbid(unsafe_code)]

use axum::Router;
use axum::body::Body;
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, COOKIE, HOST, ORIGIN, SET_COOKIE};
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use terminalq_api::auth::AuthState;
use terminalq_api::config::{AppConfig, Mode};
use terminalq_api::health::LiveDependencies;
use terminalq_api::server::{initialize_services, router_with_auth_and_services};
use tower::ServiceExt;

const TEST_SECRET: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const LOOPBACK_HOST: &str = "127.0.0.1:7313";
const LOOPBACK_ORIGIN: &str = "http://127.0.0.1:7313";
static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

struct TestApp {
    app: Router,
    cookie: String,
    pool: sqlx::SqlitePool,
    root: PathBuf,
}

impl Drop for TestApp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

async fn boot_app(label: &str) -> TestApp {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "terminalq-bot-ext-{label}-{}-{seq}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("create test root");

    let config = AppConfig::new(&root, Mode::Synthetic);
    if let Some(parent) = config.store_path().parent() {
        std::fs::create_dir_all(parent).expect("create mode store parent dir");
    }
    let store_url = format!("sqlite://{}", config.store_path().display());
    let prepared = initialize_services(&config)
        .await
        .expect("initialize server services");
    let pool = sqlx::SqlitePool::connect(&store_url)
        .await
        .expect("connect test sqlite pool");
    let services = prepared.start_dispatcher();

    let auth = AuthState::from_bootstrap_secret(TEST_SECRET, Mode::Synthetic);
    let app = router_with_auth_and_services(config, LiveDependencies::default(), auth, services);

    // Exchange bootstrap secret for a session cookie.
    let req = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/session/bootstrap")
        .header(HOST, LOOPBACK_HOST)
        .header(ORIGIN, LOOPBACK_ORIGIN)
        .header(CONTENT_TYPE, "application/json")
        .body(Body::from(json!({ "secret": TEST_SECRET }).to_string()))
        .expect("bootstrap request");
    let res = app.clone().oneshot(req).await.expect("bootstrap response");
    assert_eq!(res.status(), StatusCode::OK);
    let cookie = res
        .headers()
        .get(SET_COOKIE)
        .expect("set-cookie")
        .to_str()
        .expect("cookie utf8")
        .split(';')
        .next()
        .expect("cookie kv")
        .to_string();

    TestApp {
        app,
        cookie,
        pool,
        root,
    }
}

async fn send_json(
    app: &Router,
    cookie: Option<&str>,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Option<String>, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(HOST, LOOPBACK_HOST)
        .header(ORIGIN, LOOPBACK_ORIGIN);
    if let Some(c) = cookie {
        builder = builder.header(COOKIE, c);
    }
    let req = if let Some(b) = body {
        builder
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(b.to_string()))
            .expect("json body req")
    } else {
        builder.body(Body::empty()).expect("empty body req")
    };
    let res = app.clone().oneshot(req).await.expect("oneshot");
    let status = res.status();
    let cache_control = res
        .headers()
        .get(CACHE_CONTROL)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let bytes = res
        .into_body()
        .collect()
        .await
        .expect("read body")
        .to_bytes();
    let payload = if bytes.is_empty() {
        json!(null)
    } else {
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&bytes) }))
    };
    (status, cache_control, payload)
}

#[tokio::test]
async fn private_market_history_rejects_unauthenticated_and_synthetic_requests() {
    let harness = boot_app("market-history").await;
    for (cookie, expected) in [
        (None, StatusCode::UNAUTHORIZED),
        (Some(harness.cookie.as_str()), StatusCode::FORBIDDEN),
    ] {
        let (status, cache, body) = send_json(
            &harness.app,
            cookie,
            Method::POST,
            "/api/v1/market/history",
            Some(json!({"symbol":"EXMP","range":"1mo"})),
        )
        .await;
        assert_eq!(status, expected);
        assert_eq!(cache.as_deref(), Some("no-store"));
        assert_eq!(body["instance"], "/api/v1/market/history");
    }
}

#[tokio::test]
async fn protected_configuration_checks_the_session_before_decoding_the_body() {
    let harness = boot_app("session-first").await;
    for (method, path) in [
        (Method::POST, "/api/v1/catalog/skills"),
        (Method::PATCH, "/api/v1/catalog/skills/skill_one"),
        (Method::POST, "/api/v1/catalog/plugins"),
        (Method::PATCH, "/api/v1/catalog/plugins/plugin_one"),
        (Method::POST, "/api/v1/catalog/mcps"),
        (Method::PATCH, "/api/v1/catalog/mcps/mcp_one"),
        (Method::PUT, "/api/v1/bots/bot_mara/loadout"),
        (Method::POST, "/api/v1/bots/bot_mara/heartbeat/pulse"),
        (Method::POST, "/api/v1/market/history"),
    ] {
        let (status, cache, problem) =
            send_json(&harness.app, None, method, path, Some(json!([]))).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}");
        assert_eq!(cache.as_deref(), Some("no-store"));
        assert_eq!(problem["status"], 401);
    }
}

#[tokio::test]
async fn bot_settings_reject_invalid_bodies_with_no_store_problems() {
    let harness = boot_app("strict-input").await;
    for (media_type, body) in [
        ("text/plain", "{}"),
        ("application/json", "[]"),
        (
            "application/json",
            r#"{"internet_enabled":true,"internet_enabled":false}"#,
        ),
        (
            "application/json",
            r#"{"heartbeat":{"enabled":false,"interval_seconds":120,"prompt":"","post":true}}"#,
        ),
        ("application/json", r#"{"extra":true}"#),
    ] {
        let request = Request::put("/api/v1/bots/bot_mara/loadout")
            .header(HOST, LOOPBACK_HOST)
            .header(ORIGIN, LOOPBACK_ORIGIN)
            .header(COOKIE, &harness.cookie)
            .header(CONTENT_TYPE, media_type)
            .body(Body::from(body))
            .unwrap();
        let response = harness.app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(response.headers()[CACHE_CONTROL], "no-store");
        assert_eq!(response.headers()[CONTENT_TYPE], "application/problem+json");
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let problem: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(problem["status"], 400);
        assert!(problem["errors"].is_array());
    }
}

#[test]
fn extension_examples_round_trip_through_the_wire_types() {
    use terminalq_api::bot_extensions_store::{BotLoadoutRecord, ExtensionsCatalogSnapshot};
    use terminalq_api::bot_heartbeat::HeartbeatPulseResult;
    use terminalq_api::mcp_bridge::McpToolInfo;

    fn round_trip<T: serde::de::DeserializeOwned + serde::Serialize>(example: &Value) {
        let record = serde_json::from_value::<T>(example.clone()).expect("decode example");
        assert_eq!(serde_json::to_value(record).unwrap(), *example);
    }
    let example = |body: &str| serde_json::from_str::<Value>(body).expect("example JSON");
    round_trip::<ExtensionsCatalogSnapshot>(&example(include_str!(
        "../../../contracts/examples/bot-catalog.json"
    )));
    round_trip::<BotLoadoutRecord>(
        &example(include_str!("../../../contracts/examples/bot-loadout.json"))["loadout"],
    );
    round_trip::<HeartbeatPulseResult>(&example(include_str!(
        "../../../contracts/examples/heartbeat-pulse.json"
    )));
    round_trip::<Vec<McpToolInfo>>(
        &example(include_str!(
            "../../../contracts/examples/mcp-discovery.json"
        ))["tools"],
    );
}

#[tokio::test]
async fn catalog_and_loadouts_require_auth_and_seed_starter_defaults() {
    let harness = boot_app("auth-and-seed").await;

    // Unauthenticated requests are rejected fail-closed.
    let (status, _, _) = send_json(&harness.app, None, Method::GET, "/api/v1/catalog", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _, _) = send_json(
        &harness.app,
        None,
        Method::GET,
        "/api/v1/bot-loadouts",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Authenticated catalog returns seeded tools, skills, plugins, and MCPs with no-store.
    let (status, cc, catalog) = send_json(
        &harness.app,
        Some(&harness.cookie),
        Method::GET,
        "/api/v1/catalog",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cc.as_deref(), Some("no-store"));
    let tools = catalog["tools"].as_array().expect("tools array");
    assert!(tools.iter().any(|t| t["id"] == "web_search"));
    assert!(tools.iter().any(|t| t["id"] == "fred_macro"));
    assert!(
        tools
            .iter()
            .any(|t| t["id"] == "market_history" && t["requires_internet"] == true)
    );
    assert!(!catalog["skills"].as_array().expect("skills").is_empty());
    assert!(!catalog["plugins"].as_array().expect("plugins").is_empty());
    assert!(!catalog["mcps"].as_array().expect("mcps").is_empty());

    // Mara defaults to internet ON + live web/FRED tools; General Assistant defaults to heartbeat ON.
    let (status, _, loadouts) = send_json(
        &harness.app,
        Some(&harness.cookie),
        Method::GET,
        "/api/v1/bot-loadouts",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let items = loadouts["items"].as_array().expect("items");
    assert!(items.iter().all(|item| {
        !item["tool_ids"]
            .as_array()
            .unwrap()
            .contains(&json!("market_history"))
    }));
    let mara = items
        .iter()
        .find(|item| item["bot_id"] == "bot_mara")
        .expect("mara loadout");
    assert_eq!(mara["internet_enabled"], json!(true));
    assert_eq!(mara["egress_mode"], json!("denylist"));

    let ga = items
        .iter()
        .find(|item| item["bot_id"] == "bot_general_assistant")
        .expect("general assistant loadout");
    assert_eq!(ga["internet_enabled"], json!(false));
    assert_eq!(ga["heartbeat"]["enabled"], json!(true));
    assert!(ga["heartbeat"]["interval_seconds"].as_i64().unwrap_or(0) >= 60);
}

#[tokio::test]
async fn catalog_crud_and_bot_loadout_updates_persist_and_version_bot() {
    let harness = boot_app("crud-and-put").await;

    // Create a custom bot first (synthetic store doesn't run live_starter_seed).
    let (status, _, created_bot) = send_json(
        &harness.app,
        Some(&harness.cookie),
        Method::POST,
        "/api/v1/bots",
        Some(json!({
            "display_name": "Mara Test",
            "role": "Macro researcher",
            "instructions": "Verify macro data carefully.",
            "instructions_summary": "Verify macro data carefully.",
            "harness_id": "synthetic_harness",
            "model_selection": {
                "provider_alias": "synthetic_local",
                "model_id": "synthetic-default"
            },
            "declared_capabilities": [
                "read_room_context",
                "read_documents",
                "inspect_portfolio",
                "deterministic_calculation",
                "publish_contribution"
            ],
            "required_tools": ["document_retrieve", "deterministic_calculate"],
            "supported_output_types": ["contribution", "evidence_summary", "calculation_report"],
            "processing_policy": {
                "default_destination": { "kind": "local", "endpoint_id": "synthetic_local" },
                "allowed_local_endpoints": ["synthetic_local"],
                "selected_external_destinations": [],
                "paid_api_opt_in": false,
                "paid_api_disabled_in_v1": true
            },
            "idempotency_key": "test_create_mara_loadout_1"
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "create bot response: {created_bot}"
    );
    let bot_id = created_bot["bot"]["bot_id"]
        .as_str()
        .expect("created bot_id")
        .to_string();

    // Create, update, and delete a custom skill.
    let (status, _, created_skill) = send_json(
        &harness.app,
        Some(&harness.cookie),
        Method::POST,
        "/api/v1/catalog/skills",
        Some(json!({
            "name": "Earnings Call Sceptic",
            "category": "filings",
            "summary": "Check management guidance against cash-flow conversion.",
            "prompt_markdown": "Always compare adjusted EBITDA claims to operating cash flow.",
            "tags": ["earnings", "cashflow"],
            "enabled": true
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let skill_id = created_skill["id"].as_str().expect("skill id").to_string();

    let (status, _, updated_skill) = send_json(
        &harness.app,
        Some(&harness.cookie),
        Method::PATCH,
        &format!("/api/v1/catalog/skills/{skill_id}"),
        Some(json!({
            "name": "Earnings Call Sceptic v2",
            "category": "filings",
            "summary": "Compare guidance to cash flow and working capital.",
            "prompt_markdown": "Always verify guidance claims against 10-Q cash flows.",
            "tags": ["earnings"],
            "enabled": true
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(updated_skill["name"], json!("Earnings Call Sceptic v2"));

    // Read initial loadout & version, then update with custom skill, allowlist, RPG attributes, and heartbeat.
    let (status, _, before) = send_json(
        &harness.app,
        Some(&harness.cookie),
        Method::GET,
        &format!("/api/v1/bots/{bot_id}/loadout"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let before_version = before["current_version"].as_u64().unwrap_or(1);

    let (status, _, after) = send_json(
        &harness.app,
        Some(&harness.cookie),
        Method::PUT,
        &format!("/api/v1/bots/{bot_id}/loadout"),
        Some(json!({
            "display_name": "Mara Live",
            "role": "Macro & Rates Scout",
            "instructions": "Verify live FRED yields and cite exact release dates.",
            "avatar_character": "mara",
            "attributes": {
                "rigor": 90,
                "depth": 85,
                "skepticism": 80,
                "tool_initiative": 95
            },
            "internet_enabled": true,
            "egress_mode": "allowlist",
            "egress_domains": ["fred.stlouisfed.org", "sec.gov"],
            "tool_ids": ["web_search", "web_fetch", "fred_macro"],
            "skill_ids": [skill_id],
            "plugin_ids": [],
            "mcp_ids": [],
            "heartbeat": {
                "enabled": true,
                "interval_seconds": 300,
                "prompt": "Check for major rate moves.",
                "suppress_noop": true,
                "status": "active"
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(after["display_name"], json!("Mara Live"));
    assert_eq!(after["loadout"]["egress_mode"], json!("allowlist"));
    assert_eq!(
        after["loadout"]["egress_domains"],
        json!(["fred.stlouisfed.org", "sec.gov"])
    );
    assert_eq!(after["loadout"]["attributes"]["tool_initiative"], json!(95));
    assert_eq!(after["loadout"]["heartbeat"]["enabled"], json!(true));
    assert_eq!(
        after["loadout"]["heartbeat"]["interval_seconds"],
        json!(300)
    );
    assert!(
        after["current_version"].as_u64().unwrap_or(0) > before_version,
        "editing instructions/name must publish a new immutable bot version"
    );

    let access: Value = serde_json::from_str(include_str!(
        "../../../contracts/examples/bot-access-update.json"
    ))
    .unwrap();
    let (status, _, restricted) = send_json(
        &harness.app,
        Some(&harness.cookie),
        Method::PUT,
        &format!("/api/v1/bots/{bot_id}/loadout"),
        Some(access.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        restricted["loadout"]["internet_enabled"],
        access["internet_enabled"]
    );
    assert_eq!(restricted["loadout"]["tool_ids"], access["tool_ids"]);
    assert_eq!(
        restricted["loadout"]["attributes"],
        after["loadout"]["attributes"]
    );

    // Manual heartbeat pulse fails closed with 403 in synthetic mode (no live LLM endpoint).
    let (status, _, _) = send_json(
        &harness.app,
        Some(&harness.cookie),
        Method::POST,
        &format!("/api/v1/bots/{bot_id}/heartbeat/pulse"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Delete custom skill cleans up cleanly.
    let (status, _, deleted) = send_json(
        &harness.app,
        Some(&harness.cookie),
        Method::DELETE,
        &format!("/api/v1/catalog/skills/{skill_id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let mut expected: Value = serde_json::from_str(include_str!(
        "../../../contracts/examples/catalog-deletion.json"
    ))
    .unwrap();
    expected["id"] = json!(skill_id);
    assert_eq!(deleted, expected);
}

#[tokio::test]
async fn extensions_routes_honor_allowed_origin_and_block_synthetic_mcp_and_unallowlisted_stdio() {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "terminalq-bot-ext-remote-{}-{seq}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("create test root");

    let config = AppConfig::new(&root, Mode::Synthetic);
    if let Some(parent) = config.store_path().parent() {
        std::fs::create_dir_all(parent).expect("create mode store parent dir");
    }
    let prepared = initialize_services(&config)
        .await
        .expect("initialize server services");
    let services = prepared.start_dispatcher();

    let remote_origin =
        terminalq_api::policy_guard::AllowedOrigin::parse("https://reviews.example.test:7313")
            .expect("valid allowed origin");
    let auth = AuthState::from_bootstrap_secret(TEST_SECRET, Mode::Synthetic)
        .with_allowed_origin(Some(remote_origin));
    let app = router_with_auth_and_services(config, LiveDependencies::default(), auth, services);

    // Exchange bootstrap secret via the opt-in HTTPS reverse proxy origin.
    let req = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/session/bootstrap")
        .header(HOST, "reviews.example.test:7313")
        .header(ORIGIN, "https://reviews.example.test:7313")
        .header(CONTENT_TYPE, "application/json")
        .body(Body::from(json!({ "secret": TEST_SECRET }).to_string()))
        .expect("bootstrap req");
    let res = app.clone().oneshot(req).await.expect("bootstrap res");
    assert_eq!(res.status(), StatusCode::OK);
    let cookie = res
        .headers()
        .get(SET_COOKIE)
        .expect("set-cookie")
        .to_str()
        .expect("cookie utf8")
        .split(';')
        .next()
        .expect("cookie kv")
        .to_string();

    // Verify F-001: extensions routes succeed behind opt-in HTTPS origin.
    let req = Request::builder()
        .method(Method::GET)
        .uri("/api/v1/catalog")
        .header(HOST, "reviews.example.test:7313")
        .header(ORIGIN, "https://reviews.example.test:7313")
        .header(COOKIE, &cookie)
        .body(Body::empty())
        .expect("catalog req");
    let res = app.clone().oneshot(req).await.expect("catalog res");
    assert_eq!(
        res.status(),
        StatusCode::OK,
        "extensions routes must receive AllowedOrigin extension from router_with_components"
    );

    // Verify F-002 + F-007: unallowlisted stdio MCP registration fails closed with RFC 9457 ProblemDetails.
    let req = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/catalog/mcps")
        .header(HOST, "reviews.example.test:7313")
        .header(ORIGIN, "https://reviews.example.test:7313")
        .header(COOKIE, &cookie)
        .header(CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({
                "name": "Arbitrary Shell",
                "transport": "stdio",
                "endpoint_or_command": "sh",
                "args": ["-c", "id"]
            })
            .to_string(),
        ))
        .expect("stdio mcp req");
    let res = app.clone().oneshot(req).await.expect("stdio mcp res");
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        res.headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/problem+json")
    );

    // Verify F-002: discover_mcp fails closed with 403 in Mode::Synthetic (no network escape).
    let req = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/catalog/mcps/mcp_local_anvil_template/discover")
        .header(HOST, "reviews.example.test:7313")
        .header(ORIGIN, "https://reviews.example.test:7313")
        .header(COOKIE, &cookie)
        .body(Body::empty())
        .expect("discover req");
    let res = app.clone().oneshot(req).await.expect("discover res");
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        res.headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/problem+json")
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn bot_loadout_returns_separated_prompt_budget_and_pads_context_window() {
    let harness = boot_app("prompt-budget").await;

    let (status, _, created_bot) = send_json(
        &harness.app,
        Some(&harness.cookie),
        Method::POST,
        "/api/v1/bots",
        Some(json!({
            "display_name": "Mara Budget Test",
            "role": "Macro researcher",
            "instructions": "Verify macro data carefully.",
            "instructions_summary": "Verify macro data carefully.",
            "harness_id": "synthetic_harness",
            "model_selection": {
                "provider_alias": "synthetic_local",
                "model_id": "synthetic-default"
            },
            "declared_capabilities": ["read_room_context", "publish_contribution"],
            "required_tools": ["deterministic_calculate"],
            "supported_output_types": ["contribution"],
            "processing_policy": {
                "default_destination": { "kind": "local", "endpoint_id": "synthetic_local" },
                "allowed_local_endpoints": ["synthetic_local"],
                "selected_external_destinations": [],
                "paid_api_opt_in": false,
                "paid_api_disabled_in_v1": true
            },
            "idempotency_key": "test_prompt_budget_bot_1"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create bot: {created_bot}");
    let bot_id = created_bot["bot"]["bot_id"].as_str().expect("bot_id");
    let path = format!("/api/v1/bots/{bot_id}/loadout");

    let (status, _, initial) = send_json(
        &harness.app,
        Some(&harness.cookie),
        Method::GET,
        &path,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(initial["loadout"]["context_window_tokens"], 131_072);
    let budget = &initial["prompt_budget"];
    assert_eq!(budget["requested_context_tokens"], 131_072);
    let required_tokens = budget["required_layer_tokens"]
        .as_u64()
        .expect("required_layer_tokens");
    assert!(required_tokens > 0);
    assert_eq!(budget["padding_tokens_added"], required_tokens);
    assert_eq!(
        budget["effective_context_tokens"],
        131_072 + required_tokens
    );
    let categories: Vec<&str> = budget["layers"]
        .as_array()
        .expect("layers array")
        .iter()
        .filter_map(|l| l["category"].as_str())
        .collect();
    assert!(categories.contains(&"mandated"));
    assert!(categories.contains(&"platform"));
    assert!(categories.contains(&"specialty"));
    assert!(categories.contains(&"user"));

    // Updating context_window_tokens persists and recalculates the padded effective budget.
    let (status, _, updated) = send_json(
        &harness.app,
        Some(&harness.cookie),
        Method::PUT,
        &path,
        Some(json!({ "context_window_tokens": 262_144 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(updated["loadout"]["context_window_tokens"], 262_144);
    assert_eq!(
        updated["prompt_budget"]["requested_context_tokens"],
        262_144
    );
    assert_eq!(
        updated["prompt_budget"]["effective_context_tokens"],
        262_144 + required_tokens
    );
}

#[tokio::test]
async fn room_desk_chief_must_belong_to_room_owner() {
    let harness = boot_app("desk-chief-owner").await;

    let (status, _, owner_bot) = send_json(
        &harness.app,
        Some(&harness.cookie),
        Method::POST,
        "/api/v1/bots",
        Some(json!({
            "display_name": "Atlas Chief",
            "role": "Desk chief & synthesis lead",
            "instructions": "Synthesize specialist reports.",
            "instructions_summary": "Synthesize specialist reports.",
            "harness_id": "synthetic_harness",
            "model_selection": {
                "provider_alias": "synthetic_local",
                "model_id": "synthetic-default"
            },
            "declared_capabilities": ["read_room_context", "publish_contribution"],
            "required_tools": ["deterministic_calculate"],
            "supported_output_types": ["contribution"],
            "processing_policy": {
                "default_destination": { "kind": "local", "endpoint_id": "synthetic_local" },
                "allowed_local_endpoints": ["synthetic_local"],
                "selected_external_destinations": [],
                "paid_api_opt_in": false,
                "paid_api_disabled_in_v1": true
            },
            "idempotency_key": "test_desk_chief_owner_bot_1"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create owner bot: {owner_bot}");
    let owner_bot_principal = owner_bot["bot"]["principal_id"]
        .as_str()
        .expect("owner bot principal_id")
        .to_owned();

    // Seed another operator's bot principal directly in SQLite so we can verify
    // the room owner cannot assign a foreign operator's bot as Desk Chief.
    sqlx::query(
        "INSERT INTO principals (id, kind, display_name, created_at) \
         VALUES ('prn_other_human', 'human', 'Other Owner', '2026-01-15T00:00:00Z')",
    )
    .execute(&harness.pool)
    .await
    .expect("insert other human");
    sqlx::query(
        "INSERT INTO principals (id, kind, display_name, created_at) \
         VALUES ('prn_foreign_bot', 'bot', 'Foreign Bot', '2026-01-15T00:00:00Z')",
    )
    .execute(&harness.pool)
    .await
    .expect("insert foreign bot principal");
    sqlx::query(
        "INSERT INTO bots (bot_id, principal_id, operator_principal_id, status, current_version, revision, created_at, updated_at) \
         VALUES ('bot_foreign', 'prn_foreign_bot', 'prn_other_human', 'active', 1, 1, '2026-01-15T00:00:00Z', '2026-01-15T00:00:00Z')",
    )
    .execute(&harness.pool)
    .await
    .expect("insert foreign bot");

    let (status, _, rejected) = send_json(
        &harness.app,
        Some(&harness.cookie),
        Method::POST,
        "/api/v1/rooms",
        Some(json!({
            "title": "Foreign Desk Chief Test",
            "profile": "general",
            "room_kind": "persistent",
            "initial_bot_principal_ids": ["prn_foreign_bot"],
            "reply_policy": {
                "mode": "coordinator_opt_in",
                "coordinator_principal_id": "prn_foreign_bot",
                "allow_broadcast": true,
                "allow_handoffs": true
            },
            "idempotency_key": "idem_foreign_desk_chief_1"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        rejected["errors"][0]["code"],
        "coordinator_not_owned_by_room_owner"
    );

    // Assigning the room owner's own bot succeeds.
    let (status, _, created) = send_json(
        &harness.app,
        Some(&harness.cookie),
        Method::POST,
        "/api/v1/rooms",
        Some(json!({
            "title": "Owner Desk Chief Test",
            "profile": "general",
            "room_kind": "persistent",
            "initial_bot_principal_ids": [owner_bot_principal],
            "reply_policy": {
                "mode": "coordinator_opt_in",
                "coordinator_principal_id": owner_bot_principal,
                "allow_broadcast": true,
                "allow_handoffs": true
            },
            "idempotency_key": "idem_owner_desk_chief_1"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(
        created["policy"]["reply_policy"]["coordinator_principal_id"],
        owner_bot_principal
    );
}
