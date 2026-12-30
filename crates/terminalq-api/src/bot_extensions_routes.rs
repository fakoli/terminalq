//! Authenticated `/api/v1` endpoints for the maintained Skills, Plugins, and
//! MCPs catalog, per-bot RPG Character Sheet loadouts (attributes, system
//! prompt, internet egress allowlist/denylist, heartbeat), live MCP tool
//! discovery, and manual heartbeat pulses.

#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::time::SystemTime;

use axum::Router;
use axum::body::Bytes;
use axum::extract::Request;
use axum::extract::rejection::BytesRejection;
use axum::extract::{Path, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use terminalq_domain::bot::{BotId, BotVersion, HarnessId, ModelSelection};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::Revision;
use terminalq_store::dispatch::EventDispatchHandle;
use terminalq_store::runtime_bots::{PublishBotVersionCommand, RuntimeBotStore};

use crate::auth::AuthState;
use crate::bot_egress::{BotEgressPolicy, EgressMode, normalize_domain_list};
use crate::bot_extensions_store::{
    BotAttributes, BotExtensionsStore, BotHeartbeatConfig, BotLoadoutRecord, CatalogMcpRecord,
    CatalogPluginRecord, CatalogSkillRecord, MAX_HEARTBEAT_INTERVAL_SECONDS,
    MIN_HEARTBEAT_INTERVAL_SECONDS,
};
use crate::bot_heartbeat::execute_bot_heartbeat_pulse;
use crate::config::Mode;
use crate::errors::{CACHE_CONTROL_NO_STORE, ForbiddenCode, NotFoundCode, ProblemDetails};
use crate::mcp_bridge::{McpTransport, discover_mcp_tools, validate_stdio_executable_allowed};
use crate::policy_guard::{
    AllowedOrigin, apply_no_store_headers, validate_request_host_and_origin,
};
use crate::routes::{Input, is_application_json};

#[derive(Clone)]
pub struct BotExtensionsRoutesState {
    pub auth: AuthState,
    pub mode: Mode,
    pub pool: SqlitePool,
    pub extensions: BotExtensionsStore,
    pub dispatcher: EventDispatchHandle,
    pub local_anvil_endpoint_url: Option<String>,
}

pub fn router(state: BotExtensionsRoutesState) -> Router {
    Router::new()
        .route(
            crate::market_history::PATH,
            post(crate::market_history::history),
        )
        .route("/api/v1/catalog", get(get_catalog))
        .route("/api/v1/catalog/skills", post(create_skill))
        .route(
            "/api/v1/catalog/skills/{id}",
            axum::routing::patch(update_skill).delete(delete_skill),
        )
        .route("/api/v1/catalog/plugins", post(create_plugin))
        .route(
            "/api/v1/catalog/plugins/{id}",
            axum::routing::patch(update_plugin).delete(delete_plugin),
        )
        .route("/api/v1/catalog/mcps", post(create_mcp))
        .route(
            "/api/v1/catalog/mcps/{id}",
            axum::routing::patch(update_mcp).delete(delete_mcp),
        )
        .route("/api/v1/catalog/mcps/{id}/discover", post(discover_mcp))
        .route("/api/v1/bot-loadouts", get(list_bot_loadouts))
        .route(
            "/api/v1/bots/{bot_id}/loadout",
            get(get_bot_loadout).put(put_bot_loadout),
        )
        .route(
            "/api/v1/bots/{bot_id}/heartbeat/pulse",
            post(pulse_heartbeat),
        )
        .layer(middleware::from_fn(enforce_extensions_safety))
        .with_state(state)
}

async fn enforce_extensions_safety(request: Request, next: Next) -> Response {
    let instance = request.uri().path().to_owned();
    let allowed_origin = request.extensions().get::<AllowedOrigin>();
    if let Err(code) =
        validate_request_host_and_origin(request.headers(), request.method(), allowed_origin)
    {
        let mut resp = ProblemDetails::forbidden(code, &instance).into_response();
        apply_no_store_headers(&mut resp);
        return resp;
    }
    let mut response = next.run(request).await;
    apply_no_store_headers(&mut response);
    response
}

fn now_utc() -> DateTime<Utc> {
    DateTime::<Utc>::from(SystemTime::now())
}

pub(crate) fn require_session(
    auth: &AuthState,
    headers: &HeaderMap,
    instance: &str,
) -> Result<crate::auth::Session, Response> {
    let Some(session) = crate::routes::authenticated_session(auth, headers) else {
        let mut resp = ProblemDetails::unauthorized(instance).into_response();
        apply_no_store_headers(&mut resp);
        return Err(resp);
    };
    let spoofed = crate::policy_guard::extract_client_supplied_principals(headers);
    if spoofed
        .iter()
        .any(|claimed| claimed.trim() != session.principal.principal_id)
    {
        let mut resp =
            ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response();
        apply_no_store_headers(&mut resp);
        return Err(resp);
    }
    Ok(session)
}

fn json_ok<T: Serialize>(status: StatusCode, payload: &T) -> Response {
    let body = serde_json::to_vec(payload).unwrap_or_else(|_| b"{}".to_vec());
    let mut resp = (status, body).into_response();
    resp.headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    resp.headers_mut().insert(
        CACHE_CONTROL,
        HeaderValue::from_static(CACHE_CONTROL_NO_STORE),
    );
    apply_no_store_headers(&mut resp);
    resp
}

fn bad_request(message: &str) -> Response {
    let mut resp = ProblemDetails::validation_field(
        "/api/v1/bot-extensions",
        "request",
        "invalid_request",
        message,
    )
    .into_response();
    apply_no_store_headers(&mut resp);
    resp
}

fn not_found(_message: &str) -> Response {
    let mut resp =
        ProblemDetails::not_found(NotFoundCode::NotFound, "/api/v1/bot-extensions").into_response();
    apply_no_store_headers(&mut resp);
    resp
}

fn forbidden(instance: &str) -> Response {
    let mut resp = ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response();
    apply_no_store_headers(&mut resp);
    resp
}

fn internal_err(_internal_detail: &str) -> Response {
    let mut resp = ProblemDetails::internal("/api/v1/bot-extensions").into_response();
    apply_no_store_headers(&mut resp);
    resp
}

fn slugify_catalog_id(prefix: &str, name: &str) -> String {
    let mut slug = String::new();
    let mut prev_underscore = false;
    for ch in name.trim().to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch);
            prev_underscore = false;
        } else if !prev_underscore && !slug.is_empty() {
            slug.push('_');
            prev_underscore = true;
        }
    }
    let trimmed = slug.trim_matches('_');
    let base = if trimmed.is_empty() {
        "custom"
    } else {
        trimmed
    };
    let nonce = now_utc().timestamp_millis() % 100_000;
    format!(
        "{prefix}_{}_{nonce}",
        base.chars().take(36).collect::<String>()
    )
}

fn valid_avatar_id(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "assistant" => "assistant",
        "atlas" => "atlas",
        "mara" => "mara",
        "vigil" => "vigil",
        "quill" => "quill",
        "ledger" => "ledger",
        _ => "assistant",
    }
    .to_owned()
}

// ============================================================================
// Catalog handlers
// ============================================================================

async fn get_catalog(
    State(state): State<BotExtensionsRoutesState>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = require_session(&state.auth, &headers, "/api/v1/catalog") {
        return resp;
    }
    match state.extensions.get_catalog().await {
        Ok(snapshot) => json_ok(StatusCode::OK, &snapshot),
        Err(err) => internal_err(&err),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct UpsertSkillRequest {
    id: Option<String>,
    name: String,
    #[serde(default = "default_custom_category")]
    category: String,
    summary: String,
    prompt_markdown: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default = "default_true")]
    enabled: bool,
}

fn default_custom_category() -> String {
    "custom".to_owned()
}

const fn default_true() -> bool {
    true
}

async fn create_skill(
    State(state): State<BotExtensionsRoutesState>,
    headers: HeaderMap,
    Input(req): Input<UpsertSkillRequest>,
) -> Response {
    if let Err(resp) = require_session(&state.auth, &headers, "/api/v1/catalog/skills") {
        return resp;
    }
    if req.name.trim().is_empty() || req.prompt_markdown.trim().is_empty() {
        return bad_request("Skill name and prompt instructions are required.");
    }
    let now = now_utc().to_rfc3339_opts(SecondsFormat::Secs, true);
    let id = req
        .id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| slugify_catalog_id("skill", &req.name));
    let record = CatalogSkillRecord {
        id,
        name: req.name.trim().chars().take(80).collect(),
        category: req.category.trim().chars().take(32).collect(),
        summary: req.summary.trim().chars().take(240).collect(),
        prompt_markdown: req.prompt_markdown.trim().chars().take(4_000).collect(),
        tags: req
            .tags
            .into_iter()
            .map(|t| t.trim().to_ascii_lowercase())
            .filter(|t| !t.is_empty())
            .take(8)
            .collect(),
        builtin: false,
        enabled: req.enabled,
        created_at: now.clone(),
        updated_at: now,
    };
    match state.extensions.upsert_skill(&record).await {
        Ok(saved) => json_ok(StatusCode::CREATED, &saved),
        Err(err) => internal_err(&err),
    }
}

async fn update_skill(
    State(state): State<BotExtensionsRoutesState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Input(req): Input<UpsertSkillRequest>,
) -> Response {
    if let Err(resp) = require_session(&state.auth, &headers, "/api/v1/catalog/skills") {
        return resp;
    }
    let existing = match state.extensions.get_skill(&id).await {
        Ok(Some(e)) => e,
        Ok(None) => return not_found("Skill not found."),
        Err(err) => return internal_err(&err),
    };
    let now = now_utc().to_rfc3339_opts(SecondsFormat::Secs, true);
    let updated = CatalogSkillRecord {
        id,
        name: if req.name.trim().is_empty() {
            existing.name
        } else {
            req.name.trim().chars().take(80).collect()
        },
        category: if req.category.trim().is_empty() {
            existing.category
        } else {
            req.category.trim().chars().take(32).collect()
        },
        summary: req.summary.trim().chars().take(240).collect(),
        prompt_markdown: if req.prompt_markdown.trim().is_empty() {
            existing.prompt_markdown
        } else {
            req.prompt_markdown.trim().chars().take(4_000).collect()
        },
        tags: req
            .tags
            .into_iter()
            .map(|t| t.trim().to_ascii_lowercase())
            .filter(|t| !t.is_empty())
            .take(8)
            .collect(),
        builtin: existing.builtin,
        enabled: req.enabled,
        created_at: existing.created_at,
        updated_at: now,
    };
    match state.extensions.upsert_skill(&updated).await {
        Ok(saved) => json_ok(StatusCode::OK, &saved),
        Err(err) => internal_err(&err),
    }
}

async fn delete_skill(
    State(state): State<BotExtensionsRoutesState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Err(resp) = require_session(&state.auth, &headers, "/api/v1/catalog/skills") {
        return resp;
    }
    match state.extensions.delete_skill(&id).await {
        Ok(true) => json_ok(
            StatusCode::OK,
            &serde_json::json!({ "deleted": true, "id": id }),
        ),
        Ok(false) => not_found("Skill not found."),
        Err(err) => internal_err(&err),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct UpsertPluginRequest {
    id: Option<String>,
    name: String,
    #[serde(default = "default_custom_category")]
    category: String,
    summary: String,
    #[serde(default)]
    tool_ids: Vec<String>,
    #[serde(default)]
    skill_ids: Vec<String>,
    #[serde(default)]
    mcp_ids: Vec<String>,
    #[serde(default)]
    default_domains: Vec<String>,
    #[serde(default = "default_true")]
    enabled: bool,
}

async fn create_plugin(
    State(state): State<BotExtensionsRoutesState>,
    headers: HeaderMap,
    Input(req): Input<UpsertPluginRequest>,
) -> Response {
    if let Err(resp) = require_session(&state.auth, &headers, "/api/v1/catalog/plugins") {
        return resp;
    }
    if req.name.trim().is_empty() {
        return bad_request("Plugin name is required.");
    }
    let now = now_utc().to_rfc3339_opts(SecondsFormat::Secs, true);
    let id = req
        .id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| slugify_catalog_id("plugin", &req.name));
    let record = CatalogPluginRecord {
        id,
        name: req.name.trim().chars().take(80).collect(),
        category: req.category.trim().chars().take(32).collect(),
        summary: req.summary.trim().chars().take(240).collect(),
        tool_ids: req.tool_ids,
        skill_ids: req.skill_ids,
        mcp_ids: req.mcp_ids,
        default_domains: normalize_domain_list(req.default_domains),
        builtin: false,
        enabled: req.enabled,
        created_at: now.clone(),
        updated_at: now,
    };
    match state.extensions.upsert_plugin(&record).await {
        Ok(saved) => json_ok(StatusCode::CREATED, &saved),
        Err(err) => internal_err(&err),
    }
}

async fn update_plugin(
    State(state): State<BotExtensionsRoutesState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Input(req): Input<UpsertPluginRequest>,
) -> Response {
    if let Err(resp) = require_session(&state.auth, &headers, "/api/v1/catalog/plugins") {
        return resp;
    }
    let existing = match state.extensions.get_plugin(&id).await {
        Ok(Some(e)) => e,
        Ok(None) => return not_found("Plugin not found."),
        Err(err) => return internal_err(&err),
    };
    let now = now_utc().to_rfc3339_opts(SecondsFormat::Secs, true);
    let updated = CatalogPluginRecord {
        id,
        name: if req.name.trim().is_empty() {
            existing.name
        } else {
            req.name.trim().chars().take(80).collect()
        },
        category: req.category.trim().chars().take(32).collect(),
        summary: req.summary.trim().chars().take(240).collect(),
        tool_ids: req.tool_ids,
        skill_ids: req.skill_ids,
        mcp_ids: req.mcp_ids,
        default_domains: normalize_domain_list(req.default_domains),
        builtin: existing.builtin,
        enabled: req.enabled,
        created_at: existing.created_at,
        updated_at: now,
    };
    match state.extensions.upsert_plugin(&updated).await {
        Ok(saved) => json_ok(StatusCode::OK, &saved),
        Err(err) => internal_err(&err),
    }
}

async fn delete_plugin(
    State(state): State<BotExtensionsRoutesState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Err(resp) = require_session(&state.auth, &headers, "/api/v1/catalog/plugins") {
        return resp;
    }
    match state.extensions.delete_plugin(&id).await {
        Ok(true) => json_ok(
            StatusCode::OK,
            &serde_json::json!({ "deleted": true, "id": id }),
        ),
        Ok(false) => not_found("Plugin not found."),
        Err(err) => internal_err(&err),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct UpsertMcpRequest {
    id: Option<String>,
    name: String,
    #[serde(default = "default_mcp_category")]
    category: String,
    #[serde(default)]
    summary: String,
    transport: McpTransport,
    endpoint_or_command: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    allowed_tools: Vec<String>,
    #[serde(default = "default_true")]
    read_only: bool,
    #[serde(default)]
    allow_loopback: bool,
    #[serde(default = "default_mcp_timeout")]
    timeout_ms: u64,
    #[serde(default = "default_true")]
    enabled: bool,
}

fn default_mcp_category() -> String {
    "mcp".to_owned()
}

const fn default_mcp_timeout() -> u64 {
    10_000
}

async fn create_mcp(
    State(state): State<BotExtensionsRoutesState>,
    headers: HeaderMap,
    Input(req): Input<UpsertMcpRequest>,
) -> Response {
    if let Err(resp) = require_session(&state.auth, &headers, "/api/v1/catalog/mcps") {
        return resp;
    }
    if req.name.trim().is_empty() || req.endpoint_or_command.trim().is_empty() {
        return bad_request("MCP server name and endpoint/command are required.");
    }
    if req.transport == McpTransport::Stdio {
        if let Err(err) = validate_stdio_executable_allowed(&req.endpoint_or_command) {
            return bad_request(&err.message);
        }
    }
    let now = now_utc().to_rfc3339_opts(SecondsFormat::Secs, true);
    let id = req
        .id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| slugify_catalog_id("mcp", &req.name));
    let record = CatalogMcpRecord {
        id,
        name: req.name.trim().chars().take(80).collect(),
        category: req.category.trim().chars().take(32).collect(),
        summary: req.summary.trim().chars().take(240).collect(),
        transport: req.transport,
        endpoint_or_command: req.endpoint_or_command.trim().chars().take(512).collect(),
        args: req.args.into_iter().take(32).collect(),
        allowed_tools: req
            .allowed_tools
            .into_iter()
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty())
            .take(64)
            .collect(),
        read_only: req.read_only,
        allow_loopback: req.allow_loopback,
        timeout_ms: req.timeout_ms,
        builtin: false,
        enabled: req.enabled,
        created_at: now.clone(),
        updated_at: now,
    };
    match state.extensions.upsert_mcp(&record).await {
        Ok(saved) => json_ok(StatusCode::CREATED, &saved),
        Err(err) => internal_err(&err),
    }
}

async fn update_mcp(
    State(state): State<BotExtensionsRoutesState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Input(req): Input<UpsertMcpRequest>,
) -> Response {
    if let Err(resp) = require_session(&state.auth, &headers, "/api/v1/catalog/mcps") {
        return resp;
    }
    let existing = match state.extensions.get_mcp(&id).await {
        Ok(Some(e)) => e,
        Ok(None) => return not_found("MCP server not found."),
        Err(err) => return internal_err(&err),
    };
    let next_endpoint: String = if req.endpoint_or_command.trim().is_empty() {
        existing.endpoint_or_command
    } else {
        req.endpoint_or_command.trim().chars().take(512).collect()
    };
    if req.transport == McpTransport::Stdio {
        if let Err(err) = validate_stdio_executable_allowed(&next_endpoint) {
            return bad_request(&err.message);
        }
    }
    let now = now_utc().to_rfc3339_opts(SecondsFormat::Secs, true);
    let updated = CatalogMcpRecord {
        id,
        name: if req.name.trim().is_empty() {
            existing.name
        } else {
            req.name.trim().chars().take(80).collect()
        },
        category: req.category.trim().chars().take(32).collect(),
        summary: req.summary.trim().chars().take(240).collect(),
        transport: req.transport,
        endpoint_or_command: next_endpoint,
        args: req.args.into_iter().take(32).collect(),
        allowed_tools: req
            .allowed_tools
            .into_iter()
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty())
            .take(64)
            .collect(),
        read_only: req.read_only,
        allow_loopback: req.allow_loopback,
        timeout_ms: req.timeout_ms,
        builtin: existing.builtin,
        enabled: req.enabled,
        created_at: existing.created_at,
        updated_at: now,
    };
    match state.extensions.upsert_mcp(&updated).await {
        Ok(saved) => json_ok(StatusCode::OK, &saved),
        Err(err) => internal_err(&err),
    }
}

async fn delete_mcp(
    State(state): State<BotExtensionsRoutesState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Err(resp) = require_session(&state.auth, &headers, "/api/v1/catalog/mcps") {
        return resp;
    }
    match state.extensions.delete_mcp(&id).await {
        Ok(true) => json_ok(
            StatusCode::OK,
            &serde_json::json!({ "deleted": true, "id": id }),
        ),
        Ok(false) => not_found("MCP server not found."),
        Err(err) => internal_err(&err),
    }
}

async fn discover_mcp(
    State(state): State<BotExtensionsRoutesState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Err(resp) = require_session(&state.auth, &headers, "/api/v1/catalog/mcps") {
        return resp;
    }
    // Synthetic mode must never perform live outbound network requests or spawn local processes.
    if state.mode == Mode::Synthetic {
        return forbidden("/api/v1/catalog/mcps/discover");
    }
    let mcp = match state.extensions.get_mcp(&id).await {
        Ok(Some(m)) => m,
        Ok(None) => return not_found("MCP server not found."),
        Err(err) => return internal_err(&err),
    };
    if mcp.transport == McpTransport::Stdio {
        if let Err(err) = validate_stdio_executable_allowed(&mcp.endpoint_or_command) {
            return json_ok(
                StatusCode::OK,
                &serde_json::json!({
                    "mcp_id": id,
                    "ok": false,
                    "error": err.message,
                    "code": err.code,
                    "tools": []
                }),
            );
        }
    }
    let policy = BotEgressPolicy::unrestricted();
    match discover_mcp_tools(&mcp.to_bridge_config(), &policy).await {
        Ok(tools) => json_ok(
            StatusCode::OK,
            &serde_json::json!({ "mcp_id": id, "ok": true, "tools": tools }),
        ),
        Err(err) => json_ok(
            StatusCode::OK,
            &serde_json::json!({ "mcp_id": id, "ok": false, "error": err.message, "code": err.code, "tools": [] }),
        ),
    }
}

// ============================================================================
// Bot Loadout & Character Sheet handlers
// ============================================================================

#[derive(Debug, Serialize)]
struct BotLoadoutFullResponse {
    bot_id: String,
    principal_id: String,
    display_name: String,
    role: String,
    instructions: String,
    model_id: String,
    provider_alias: String,
    current_version: u32,
    revision: u64,
    loadout: BotLoadoutRecord,
    effective_tool_ids: Vec<String>,
    effective_skill_ids: Vec<String>,
    effective_mcp_ids: Vec<String>,
}

async fn list_bot_loadouts(
    State(state): State<BotExtensionsRoutesState>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = require_session(&state.auth, &headers, "/api/v1/bot-loadouts") {
        return resp;
    }
    match state.extensions.list_bot_loadouts().await {
        Ok(items) => json_ok(StatusCode::OK, &serde_json::json!({ "items": items })),
        Err(err) => internal_err(&err),
    }
}

async fn build_full_bot_loadout_response(
    state: &BotExtensionsRoutesState,
    bot_id_raw: &str,
) -> Result<BotLoadoutFullResponse, Response> {
    let bot_id = BotId::parse(bot_id_raw).map_err(|_| bad_request("Invalid bot_id."))?;
    let bot_store = RuntimeBotStore::new(state.pool.clone());
    let detail = bot_store
        .get_bot_detail(&bot_id, None)
        .await
        .map_err(|_| not_found("Bot not found."))?;
    let current_ver = BotVersion::new(detail.bot.current_version)
        .map_err(|_| internal_err("Invalid bot version."))?;
    let instructions = bot_store
        .get_bot_version_instructions(&bot_id, current_ver)
        .await
        .unwrap_or_else(|_| detail.bot.definition.instructions_summary.clone());

    let resolved = state
        .extensions
        .resolve_bot_loadout(bot_id.as_str())
        .await
        .map_err(|e| internal_err(&e))?;

    Ok(BotLoadoutFullResponse {
        bot_id: detail.bot.bot_id,
        principal_id: detail.bot.principal_id,
        display_name: detail.bot.definition.display_name,
        role: detail.bot.definition.role,
        instructions,
        model_id: detail.bot.definition.model_selection.model_id,
        provider_alias: detail.bot.definition.model_selection.provider_alias,
        current_version: detail.bot.current_version,
        revision: detail.bot.revision,
        effective_tool_ids: resolved.effective_tool_ids.into_iter().collect(),
        effective_skill_ids: resolved
            .effective_skills
            .into_iter()
            .map(|s| s.id)
            .collect(),
        effective_mcp_ids: resolved.effective_mcps.into_iter().map(|m| m.id).collect(),
        loadout: resolved.loadout,
    })
}

async fn get_bot_loadout(
    State(state): State<BotExtensionsRoutesState>,
    headers: HeaderMap,
    Path(bot_id): Path<String>,
) -> Response {
    if let Err(resp) = require_session(&state.auth, &headers, "/api/v1/bots/loadout") {
        return resp;
    }
    match build_full_bot_loadout_response(&state, &bot_id).await {
        Ok(resp) => json_ok(StatusCode::OK, &resp),
        Err(resp) => resp,
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PutBotLoadoutRequest {
    display_name: Option<String>,
    role: Option<String>,
    instructions: Option<String>,
    model_id: Option<String>,
    avatar_character: Option<String>,
    attributes: Option<BotAttributes>,
    internet_enabled: Option<bool>,
    egress_mode: Option<EgressMode>,
    egress_domains: Option<Vec<String>>,
    tool_ids: Option<Vec<String>>,
    skill_ids: Option<Vec<String>>,
    plugin_ids: Option<Vec<String>>,
    mcp_ids: Option<Vec<String>>,
    heartbeat: Option<HeartbeatUpdatePatch>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct HeartbeatUpdatePatch {
    enabled: bool,
    interval_seconds: u64,
    prompt: String,
    #[serde(default = "default_true")]
    suppress_noop: bool,
    status: Option<String>,
}

async fn put_bot_loadout(
    State(state): State<BotExtensionsRoutesState>,
    headers: HeaderMap,
    Path(bot_id_raw): Path<String>,
    Input(req): Input<PutBotLoadoutRequest>,
) -> Response {
    let session = match require_session(&state.auth, &headers, "/api/v1/bots/loadout") {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let bot_id = match BotId::parse(&bot_id_raw) {
        Ok(id) => id,
        Err(_) => return bad_request("Invalid bot_id."),
    };
    let bot_store = RuntimeBotStore::new(state.pool.clone());
    let detail = match bot_store.get_bot_detail(&bot_id, None).await {
        Ok(d) => d,
        Err(_) => return not_found("Bot not found."),
    };
    let now = now_utc().to_rfc3339_opts(SecondsFormat::Secs, true);

    // 1. If identity / system prompt / model changed, publish a new immutable bot_versions row.
    let current_ver = match BotVersion::new(detail.bot.current_version) {
        Ok(v) => v,
        Err(_) => return internal_err("Invalid bot version."),
    };
    let existing_instructions = bot_store
        .get_bot_version_instructions(&bot_id, current_ver)
        .await
        .unwrap_or_else(|_| detail.bot.definition.instructions_summary.clone());

    let next_display_name = req
        .display_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| detail.bot.definition.display_name.clone());
    let next_role = req
        .role
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| detail.bot.definition.role.clone());
    let next_instructions = req
        .instructions
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| existing_instructions.clone());
    let next_model_id = req
        .model_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| detail.bot.definition.model_selection.model_id.clone());

    let def_changed = next_display_name != detail.bot.definition.display_name
        || next_role != detail.bot.definition.role
        || next_instructions != existing_instructions
        || next_model_id != detail.bot.definition.model_selection.model_id;

    if def_changed {
        let summary_text = if next_instructions.chars().count() > 180 {
            format!(
                "{}…",
                next_instructions.chars().take(177).collect::<String>()
            )
        } else {
            next_instructions.clone()
        };
        let Ok(expected_revision) = Revision::new(detail.bot.revision) else {
            return internal_err("Invalid bot revision.");
        };
        let Ok(harness_id) = HarnessId::parse(&detail.bot.definition.harness_id) else {
            return internal_err("Invalid harness_id.");
        };
        let Ok(model_selection) = ModelSelection::new(
            detail.bot.definition.model_selection.provider_alias.clone(),
            next_model_id,
        ) else {
            return bad_request("Invalid model_id.");
        };
        let declared_capabilities = detail
            .bot
            .definition
            .parsed_declared_capabilities()
            .unwrap_or_default();
        let required_tools = detail
            .bot
            .definition
            .parsed_required_tools()
            .unwrap_or_default();
        let supported_output_types = detail
            .bot
            .definition
            .parsed_output_types()
            .unwrap_or_default();

        let Ok(operator_principal_id) = PrincipalId::parse(session.principal.principal_id) else {
            return internal_err("Invalid operator principal_id.");
        };

        if let Err(err) = bot_store
            .publish_bot_version(PublishBotVersionCommand {
                bot_id: bot_id.clone(),
                operator_principal_id,
                expected_version: current_ver,
                expected_revision,
                target_version: None,
                display_name: next_display_name.clone(),
                role: next_role,
                instructions: next_instructions,
                instructions_summary: summary_text,
                harness_id,
                model_selection,
                declared_capabilities,
                required_tools,
                supported_output_types,
                processing_policy: detail.bot.definition.processing_policy.clone(),
                occurred_at: now.clone(),
            })
            .await
        {
            return internal_err(&format!("Failed to publish updated bot version: {err}"));
        }

        // Also keep the principal display_name synced so chat messages & roster show the new name.
        let _ = sqlx::query("UPDATE principals SET display_name = ? WHERE id = ?")
            .bind(&next_display_name)
            .bind(&detail.bot.principal_id)
            .execute(&state.pool)
            .await;
    }

    // 2. Merge and persist loadout changes in BotExtensionsStore.
    let mut loadout = match state.extensions.get_bot_loadout(bot_id.as_str()).await {
        Ok(l) => l,
        Err(e) => return internal_err(&e),
    };
    if let Some(avatar) = req.avatar_character {
        loadout.avatar_character = valid_avatar_id(&avatar);
    }
    if let Some(attrs) = req.attributes {
        loadout.attributes = attrs.clamped();
    }
    if let Some(enabled) = req.internet_enabled {
        loadout.internet_enabled = enabled;
    }
    if let Some(mode) = req.egress_mode {
        loadout.egress_mode = mode;
    }
    if let Some(domains) = req.egress_domains {
        loadout.egress_domains = normalize_domain_list(domains);
    }
    if let Some(tools) = req.tool_ids {
        loadout.tool_ids = dedupe_clean(tools);
    }
    if let Some(skills) = req.skill_ids {
        loadout.skill_ids = dedupe_clean(skills);
    }
    if let Some(plugins) = req.plugin_ids {
        loadout.plugin_ids = dedupe_clean(plugins);
    }
    if let Some(mcps) = req.mcp_ids {
        loadout.mcp_ids = dedupe_clean(mcps);
    }
    if let Some(hb) = req.heartbeat {
        let was_active = loadout.heartbeat.enabled && loadout.heartbeat.status == "active";
        let next_status = if !hb.enabled {
            "off".to_owned()
        } else if hb.status.as_deref() == Some("paused") {
            "paused".to_owned()
        } else {
            "active".to_owned()
        };
        // Heartbeat invariant: re-anchor `last_fired_at = now` when enabling/resuming
        // so toggling heartbeat ON does not immediately fire a stale tick.
        let next_last_fired = if !was_active && hb.enabled && next_status == "active" {
            Some(now.clone())
        } else {
            loadout.heartbeat.last_fired_at.clone()
        };
        loadout.heartbeat = BotHeartbeatConfig {
            enabled: hb.enabled,
            interval_seconds: hb.interval_seconds.clamp(
                MIN_HEARTBEAT_INTERVAL_SECONDS,
                MAX_HEARTBEAT_INTERVAL_SECONDS,
            ),
            prompt: hb.prompt.trim().chars().take(1_000).collect(),
            suppress_noop: hb.suppress_noop,
            status: next_status,
            last_checked_at: loadout.heartbeat.last_checked_at,
            last_fired_at: next_last_fired,
            last_outcome: loadout.heartbeat.last_outcome,
            fire_count: loadout.heartbeat.fire_count,
            noop_count: loadout.heartbeat.noop_count,
        };
    }
    loadout.updated_at = now;

    if let Err(err) = state.extensions.upsert_bot_loadout(&loadout).await {
        return internal_err(&err);
    }

    match build_full_bot_loadout_response(&state, bot_id.as_str()).await {
        Ok(resp) => json_ok(StatusCode::OK, &resp),
        Err(resp) => resp,
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PulseHeartbeatRequest {
    room_id: Option<String>,
}

#[test]
fn pulse_rejects_a_misspelled_target_instead_of_selecting_the_default_room() {
    let parse = |body: &'static str| {
        Input::<PulseHeartbeatRequest>::parse(
            "/api/v1/bots/heartbeat/pulse",
            true,
            Ok(Bytes::from_static(body.as_bytes())),
        )
    };
    let explicit = parse(r#"{"room_id":"room_research"}"#).unwrap();
    assert_eq!(explicit.0.room_id.as_deref(), Some("room_research"));
    assert!(parse("{}").unwrap().0.room_id.is_none());
    assert!(
        matches!(parse(r#"{"room":"room_research"}"#), Err(response) if response.status() == StatusCode::BAD_REQUEST)
    );
}

async fn pulse_heartbeat(
    State(state): State<BotExtensionsRoutesState>,
    headers: HeaderMap,
    Path(bot_id): Path<String>,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    if let Err(resp) = require_session(&state.auth, &headers, "/api/v1/bots/heartbeat/pulse") {
        return resp;
    }
    let Some(endpoint_url) = state.local_anvil_endpoint_url.as_deref() else {
        return forbidden("/api/v1/bots/heartbeat/pulse");
    };
    if state.mode == Mode::Synthetic {
        return forbidden("/api/v1/bots/heartbeat/pulse");
    }
    let room_id = match body {
        Ok(bytes) if bytes.is_empty() => None,
        other => match Input::<PulseHeartbeatRequest>::parse(
            "/api/v1/bots/heartbeat/pulse",
            is_application_json(&headers),
            other,
        ) {
            Ok(Input(request)) => request.room_id,
            Err(response) => return response,
        },
    };
    match execute_bot_heartbeat_pulse(
        &state.pool,
        &state.extensions,
        &state.dispatcher,
        endpoint_url,
        &bot_id,
        room_id.as_deref(),
        true,
    )
    .await
    {
        Ok(result) => json_ok(StatusCode::OK, &result),
        Err(_) => bad_request("Heartbeat pulse could not be executed for this bot or target room."),
    }
}

fn dedupe_clean(items: Vec<String>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for item in items {
        let trimmed = item.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_owned()) {
            out.push(trimmed.to_owned());
        }
    }
    out
}
