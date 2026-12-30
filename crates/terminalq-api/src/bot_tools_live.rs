//! Live read-only bot tools (`web_search`, `web_fetch`, `market_quotes`, `market_history`,
//! `fred_macro`, `sec_edgar`, `deterministic_calculate`, plus equipped MCPs)
//! and bounded local LLM tool-call planning for `Mode::Live`.
//!
//! Zero paid API keys required: all web and financial lookups use free public
//! read-only endpoints gated strictly by [`crate::bot_egress`].

#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::policy::ObjectVisibility;
use terminalq_domain::room::RoomId;
use terminalq_runtime::context::{SupplementalEvidenceInput, UntrustedEvidenceKind};

use crate::bot_egress::{
    BotEgressPolicy, DEFAULT_EGRESS_TOTAL_TIMEOUT, EgressDenial, build_hardened_client_for_target,
    evaluate_url_against_policy,
};
use crate::mcp_bridge::{McpServerConfig, call_mcp_tool, discover_mcp_tools};

pub const LIVE_TOOL_WEB_SEARCH: &str = "web_search";
pub const LIVE_TOOL_WEB_FETCH: &str = "web_fetch";
pub const LIVE_TOOL_MARKET_QUOTES: &str = "market_quotes";
pub const LIVE_TOOL_MARKET_HISTORY: &str = "market_history";
pub const LIVE_TOOL_FRED_MACRO: &str = "fred_macro";
pub const LIVE_TOOL_SEC_EDGAR: &str = "sec_edgar";
pub const LIVE_TOOL_CALC: &str = "deterministic_calculate";

/// Hard upper bound on tool calls executed per live turn.
pub const MAX_LIVE_TOOL_CALLS_PER_TURN: usize = 3;
/// Maximum response body size read for web fetches (512 KiB).
const MAX_WEB_FETCH_BODY_BYTES: usize = 512 * 1024;
/// Maximum readable text extracted from a fetched web page (6 KiB).
const MAX_EXTRACTED_PAGE_CHARS: usize = 6_000;
/// Maximum HTTP redirect hops (each individually re-validated against SSRF & egress policy).
const MAX_VALIDATED_REDIRECTS: usize = 2;

/// A planned tool invocation produced by the bounded local LLM planner.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlannedLiveToolCall {
    pub tool: String,
    #[serde(default)]
    pub arguments: Value,
}

/// Sanitized outcome of executing one live tool call during a turn.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LiveToolExecutionOutcome {
    pub tool_id: String,
    pub ok: bool,
    pub status_code: String,
    pub source_name: String,
    pub source_locator: String,
    pub summary: String,
    pub content: String,
    pub elapsed_ms: u64,
}

impl LiveToolExecutionOutcome {
    /// Converts this live tool result into a fenced [`SupplementalEvidenceInput`]
    /// for safe prompt-injection-resistant injection into `ContextAssembler`.
    pub fn to_supplemental_evidence(
        &self,
        index: usize,
        recency_seq: u64,
        room_id: RoomId,
        owner: PrincipalId,
    ) -> SupplementalEvidenceInput {
        let kind = if matches!(
            self.tool_id.as_str(),
            LIVE_TOOL_WEB_SEARCH | LIVE_TOOL_WEB_FETCH
        ) {
            UntrustedEvidenceKind::WebContent
        } else {
            UntrustedEvidenceKind::ToolResult
        };
        let safe_slug = sanitize_tool_slug(&self.tool_id);
        let locator = if self.source_locator.trim().is_empty() {
            format!("tool://{safe_slug}")
        } else {
            self.source_locator.chars().take(240).collect()
        };
        let status_line = if self.ok {
            format!(
                "[LIVE TOOL RESULT: {} | source: {} | url: {}]\n{}",
                self.tool_id, self.source_name, locator, self.content
            )
        } else {
            format!(
                "[LIVE TOOL BLOCKED/FAILED: {} | code: {} | target: {}]\n{}",
                self.tool_id, self.status_code, locator, self.summary
            )
        };
        SupplementalEvidenceInput {
            ref_id: format!("live_tool_{index}_{safe_slug}"),
            kind,
            source_locator: locator,
            content: status_line,
            visibility: ObjectVisibility::Room { room_id, owner },
            mandatory_marker: None,
            revoked: false,
            recency_seq,
        }
    }
}

fn sanitize_tool_slug(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.to_ascii_lowercase().chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, '_' | '-' | '.') {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() || !out.as_bytes()[0].is_ascii_lowercase() {
        format!("t_{out}")
    } else {
        out.chars().take(80).collect()
    }
}

/// Calls the local Anvil OpenAI-compatible endpoint with a strict JSON Schema
/// to decide which (if any) equipped live tools or MCP tools to invoke for the
/// current user message.
#[allow(clippy::too_many_arguments)]
pub async fn plan_live_tool_calls(
    local_endpoint_url: &str,
    model_id: &str,
    bot_name: &str,
    bot_role: &str,
    tool_initiative: u8,
    user_message: &str,
    enabled_tools: &BTreeSet<String>,
    egress_policy: &BotEgressPolicy,
    mcps: &[McpServerConfig],
) -> Vec<PlannedLiveToolCall> {
    // Collect concrete callable tool descriptors for the planner.
    let mut descriptors = Vec::new();
    let has_internet = egress_policy.internet_enabled;

    if has_internet && enabled_tools.contains(LIVE_TOOL_WEB_SEARCH) {
        descriptors.push(
            r#"- web_search: Search the live public web for current events, news, facts, companies, or general web info. Args: {"query": "<search query>"}"#.to_owned(),
        );
    }
    if has_internet && enabled_tools.contains(LIVE_TOOL_WEB_FETCH) {
        descriptors.push(
            r#"- web_fetch: Read text content from a specific https:// URL. Args: {"url": "https://..."}"#.to_owned(),
        );
    }
    if has_internet && enabled_tools.contains(LIVE_TOOL_MARKET_QUOTES) {
        descriptors.push(
            r#"- market_quotes: Fetch live stock/ETF/index price quote from Yahoo Finance. Args: {"symbol": "AAPL"}"#.to_owned(),
        );
    }
    if has_internet && enabled_tools.contains(LIVE_TOOL_MARKET_HISTORY) {
        descriptors.push(
            r#"- market_history: Use for stock or ETF trends, historical prices and performance over time. Fetch dated daily closes and price changes from Yahoo Finance. Use range 1mo, 3mo, 6mo or 1y. For a trend with no period specified use 3mo. Args: {"symbol":"AAPL","range":"3mo"}"#.to_owned(),
        );
    }
    if has_internet && enabled_tools.contains(LIVE_TOOL_FRED_MACRO) {
        descriptors.push(
            r#"- fred_macro: Fetch latest macro economic observations from Federal Reserve FRED (e.g. DGS10, DGS2, FEDFUNDS, CPIAUCSL, UNRATE, T10Y2Y, VIXCLS). Args: {"series_id": "DGS10"}"#.to_owned(),
        );
    }
    if has_internet && enabled_tools.contains(LIVE_TOOL_SEC_EDGAR) {
        descriptors.push(
            r#"- sec_edgar: Fetch recent SEC EDGAR filings (10-K, 10-Q, 8-K) for a public US company ticker. Args: {"ticker": "AAPL"}"#.to_owned(),
        );
    }
    if enabled_tools.contains(LIVE_TOOL_CALC) {
        descriptors.push(
            r#"- deterministic_calculate: Evaluate arithmetic or financial calculation. Args: {"expression": "(105 - 100) / 100 * 100"}"#.to_owned(),
        );
    }

    // Discover available read-only tools from equipped enabled MCPs (bounded fast timeout).
    for mcp in mcps.iter().take(4) {
        if let Ok(discovered) = discover_mcp_tools(mcp, egress_policy).await {
            for tool in discovered.into_iter().take(8) {
                descriptors.push(format!(
                    "- mcp:{}:{}: {} (args JSON matching {})",
                    mcp.id,
                    tool.name,
                    if tool.description.is_empty() {
                        "MCP read-only tool"
                    } else {
                        &tool.description
                    },
                    tool.input_schema
                ));
            }
        }
    }

    if descriptors.is_empty() || tool_initiative == 0 {
        return Vec::new();
    }

    let initiative_guidance = if tool_initiative >= 75 {
        "You have HIGH tool initiative: proactively use your equipped live web/finance/MCP tools whenever the question asks about current prices, rates, news, filings, facts, URLs, or anything verifiable."
    } else if tool_initiative >= 40 {
        "Use equipped tools when live data, current facts, URLs, calculations, or MCP lookups materially improve accuracy; return [] for simple greetings or purely conceptual questions."
    } else {
        "Only call a tool when the user explicitly asks to search the web, fetch a URL, check live quotes/macro data, or run a calculation."
    };

    let system_prompt = format!(
        "You are the tool planner for {bot_name} ({bot_role}).\n\
         Decide whether to call 0 to {MAX_LIVE_TOOL_CALLS_PER_TURN} of these equipped tools BEFORE answering.\n\
         {initiative_guidance}\n\n\
         EQUIPPED TOOLS:\n{}\n\n\
         Return strict JSON: {{\"tool_calls\": [{{\"tool\": \"<tool_name>\", \"arguments_json\": \"<JSON object string>\"}}]}}.\n\
         If no tool is needed, return {{\"tool_calls\": []}}.",
        descriptors.join("\n")
    );

    let schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["tool_calls"],
        "properties": {
            "tool_calls": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["tool", "arguments_json"],
                    "properties": {
                        "tool": { "type": "string" },
                        "arguments_json": { "type": "string" }
                    }
                }
            }
        }
    });

    let body = json!({
        "model": model_id,
        "temperature": 0.0,
        "max_tokens": 384,
        "tools": [],
        "tool_choice": "none",
        "messages": [
            { "role": "system", "content": system_prompt },
            { "role": "user", "content": user_message }
        ],
        "response_format": {
            "type": "json_schema",
            "json_schema": {
                "name": "live_tool_plan",
                "strict": true,
                "schema": schema
            }
        }
    });

    let Ok(client) = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .connect_timeout(Duration::from_secs(2))
        .timeout(Duration::from_secs(18))
        .build()
    else {
        return Vec::new();
    };

    let Ok(request) = crate::router_access::chat_request(&client, local_endpoint_url) else {
        return Vec::new();
    };
    let Ok(resp) = request.json(&body).send().await else {
        return Vec::new();
    };
    if !resp.status().is_success() {
        return Vec::new();
    }
    let Ok(resp_json) = resp.json::<Value>().await else {
        return Vec::new();
    };
    let Some(content_str) = resp_json
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
    else {
        return Vec::new();
    };

    parse_planned_tool_calls(content_str)
}

fn parse_planned_tool_calls(raw: &str) -> Vec<PlannedLiveToolCall> {
    let trimmed = raw.trim();
    let cleaned = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .map(|s| s.trim().trim_end_matches("```").trim())
        .unwrap_or(trimmed);
    let Ok(val) = serde_json::from_str::<Value>(cleaned) else {
        return Vec::new();
    };
    let Some(arr) = val.get("tool_calls").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in arr.iter().take(MAX_LIVE_TOOL_CALLS_PER_TURN) {
        let Some(tool) = item.get("tool").and_then(Value::as_str) else {
            continue;
        };
        let tool = tool.trim();
        if tool.is_empty() {
            continue;
        }
        let arguments = if let Some(args_str) = item.get("arguments_json").and_then(Value::as_str) {
            serde_json::from_str::<Value>(args_str).unwrap_or_else(|_| json!({}))
        } else if let Some(args_obj) = item.get("arguments") {
            args_obj.clone()
        } else {
            json!({})
        };
        out.push(PlannedLiveToolCall {
            tool: tool.to_owned(),
            arguments,
        });
    }
    out
}

/// Executes a single planned live tool call strictly within the bot's equipped
/// toolset, MCP bindings, and egress policy.
pub async fn execute_live_tool(
    call: &PlannedLiveToolCall,
    enabled_tools: &BTreeSet<String>,
    egress_policy: &BotEgressPolicy,
    mcps: &[McpServerConfig],
) -> LiveToolExecutionOutcome {
    let started = Instant::now();
    let tool = call.tool.trim();

    // MCP invocation: `mcp:<mcp_id>:<tool_name>`
    if let Some(rest) = tool.strip_prefix("mcp:") {
        if let Some((mcp_id, mcp_tool_name)) = rest.split_once(':') {
            if let Some(cfg) = mcps.iter().find(|m| m.id == mcp_id) {
                return match call_mcp_tool(
                    cfg,
                    mcp_tool_name,
                    call.arguments.clone(),
                    egress_policy,
                )
                .await
                {
                    Ok(out) => LiveToolExecutionOutcome {
                        tool_id: tool.to_owned(),
                        ok: !out.is_error,
                        status_code: if out.is_error {
                            "mcp_tool_error".to_owned()
                        } else {
                            "ok".to_owned()
                        },
                        source_name: format!("MCP {} ({})", cfg.name, mcp_tool_name),
                        source_locator: format!("mcp://{}/{mcp_tool_name}", cfg.id),
                        summary: format!("MCP {} executed {}", cfg.name, mcp_tool_name),
                        content: out.text,
                        elapsed_ms: out.elapsed_ms,
                    },
                    Err(err) => failed_outcome(
                        tool,
                        err.code,
                        &cfg.name,
                        &format!("mcp://{}/{mcp_tool_name}", cfg.id),
                        err.message,
                        started,
                    ),
                };
            }
            return failed_outcome(
                tool,
                "mcp_not_equipped",
                "MCP Bridge",
                tool,
                format!("MCP server '{mcp_id}' is not equipped on this bot."),
                started,
            );
        }
    }

    if !enabled_tools.contains(tool) {
        return failed_outcome(
            tool,
            "tool_not_equipped",
            tool,
            &format!("tool://{tool}"),
            format!("Tool '{tool}' is not enabled on this bot."),
            started,
        );
    }

    match tool {
        LIVE_TOOL_WEB_SEARCH => execute_web_search(&call.arguments, egress_policy, started).await,
        LIVE_TOOL_WEB_FETCH => execute_web_fetch(&call.arguments, egress_policy, started).await,
        LIVE_TOOL_MARKET_QUOTES => {
            execute_market_quotes(&call.arguments, egress_policy, started).await
        }
        LIVE_TOOL_MARKET_HISTORY => {
            match crate::market_history::bot_price_history(&call.arguments, egress_policy).await {
                Ok((source_locator, content)) => LiveToolExecutionOutcome {
                    tool_id: tool.to_owned(),
                    ok: true,
                    status_code: "ok".to_owned(),
                    source_name: "Yahoo Finance".to_owned(),
                    source_locator,
                    summary: content.lines().next().unwrap_or_default().to_owned(),
                    content,
                    elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                },
                Err(denial) => failed_outcome(
                    tool,
                    denial.code,
                    "Yahoo Finance",
                    "https://query1.finance.yahoo.com",
                    denial.message,
                    started,
                ),
            }
        }
        LIVE_TOOL_FRED_MACRO => execute_fred_macro(&call.arguments, egress_policy, started).await,
        LIVE_TOOL_SEC_EDGAR => execute_sec_edgar(&call.arguments, egress_policy, started).await,
        LIVE_TOOL_CALC => execute_deterministic_calc(&call.arguments, started),
        _ => failed_outcome(
            tool,
            "unsupported_live_tool",
            tool,
            &format!("tool://{tool}"),
            format!("Tool '{tool}' has no live runner."),
            started,
        ),
    }
}

fn failed_outcome(
    tool_id: &str,
    status_code: &str,
    source_name: &str,
    source_locator: &str,
    message: String,
    started: Instant,
) -> LiveToolExecutionOutcome {
    LiveToolExecutionOutcome {
        tool_id: tool_id.to_owned(),
        ok: false,
        status_code: status_code.to_owned(),
        source_name: source_name.to_owned(),
        source_locator: source_locator.to_owned(),
        summary: message.clone(),
        content: message,
        elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
    }
}

async fn hardened_https_get(
    raw_url: &str,
    policy: &BotEgressPolicy,
    accept: &str,
    user_agent: Option<&str>,
) -> Result<(String, String), EgressDenial> {
    let mut current_url = raw_url.to_owned();
    for _hop in 0..=MAX_VALIDATED_REDIRECTS {
        let target = evaluate_url_against_policy(&current_url, policy, false)?;
        let client =
            build_hardened_client_for_target(&target, DEFAULT_EGRESS_TOTAL_TIMEOUT, user_agent)
                .await?;
        let resp = client
            .get(target.url.clone())
            .header("Accept", accept)
            .send()
            .await
            .map_err(|_| {
                EgressDenial::new(
                    "http_transport_error",
                    format!("Request to {} failed or timed out.", target.host),
                )
            })?;

        let status = resp.status();
        if status.is_redirection() {
            let Some(loc) = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
            else {
                return Err(EgressDenial::new(
                    "redirect_missing_location",
                    "Redirect response had no Location header.",
                ));
            };
            let next = target.url.join(loc).map_err(|_| {
                EgressDenial::new("invalid_redirect", "Redirect target URL was invalid.")
            })?;
            current_url = next.to_string();
            continue;
        }

        if !status.is_success() {
            return Err(EgressDenial::new(
                "http_status_error",
                format!("{} returned HTTP {}.", target.host, status.as_u16()),
            ));
        }

        let mut resp = resp;
        let mut buf = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|_| {
            EgressDenial::new("http_read_error", "Failed reading upstream response body.")
        })? {
            let remaining = MAX_WEB_FETCH_BODY_BYTES.saturating_sub(buf.len());
            if remaining == 0 {
                break;
            }
            if chunk.len() >= remaining {
                buf.extend_from_slice(&chunk[..remaining]);
                break;
            }
            buf.extend_from_slice(&chunk);
        }
        let text = String::from_utf8_lossy(&buf).into_owned();
        return Ok((target.url.to_string(), text));
    }

    Err(EgressDenial::new(
        "too_many_redirects",
        "Exceeded maximum validated redirect hops.",
    ))
}

async fn execute_web_search(
    args: &Value,
    policy: &BotEgressPolicy,
    started: Instant,
) -> LiveToolExecutionOutcome {
    let query = args
        .get("query")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if query.is_empty() {
        return failed_outcome(
            LIVE_TOOL_WEB_SEARCH,
            "missing_query",
            "Web Search",
            "https://html.duckduckgo.com",
            "web_search requires a non-empty 'query' argument.".to_owned(),
            started,
        );
    }

    if !policy.internet_enabled {
        return failed_outcome(
            LIVE_TOOL_WEB_SEARCH,
            "internet_disabled",
            "Web Search",
            "https://html.duckduckgo.com",
            "Internet access is disabled for this bot.".to_owned(),
            started,
        );
    }

    // Strictly evaluate search hosts against the bot's actual egress policy —
    // never auto-append third-party hosts in Allowlist mode (prevents transmitting
    // private room queries to hosts the operator excluded).
    let Ok(mut ddg_url) = Url::parse("https://html.duckduckgo.com/html/") else {
        return failed_outcome(
            LIVE_TOOL_WEB_SEARCH,
            "invalid_url",
            "Web Search",
            "https://html.duckduckgo.com",
            "Failed to build search URL.".to_owned(),
            started,
        );
    };
    ddg_url.query_pairs_mut().append_pair("q", query);

    let ddg_allowed = evaluate_url_against_policy(ddg_url.as_str(), policy, false);
    let mut wiki_url_opt = Url::parse("https://en.wikipedia.org/w/api.php").ok();
    if let Some(ref mut wiki_url) = wiki_url_opt {
        wiki_url
            .query_pairs_mut()
            .append_pair("action", "opensearch")
            .append_pair("search", query)
            .append_pair("limit", "5")
            .append_pair("namespace", "0")
            .append_pair("format", "json");
    }
    let wiki_allowed = wiki_url_opt
        .as_ref()
        .map(|u| evaluate_url_against_policy(u.as_str(), policy, false));

    if ddg_allowed.is_err() && wiki_allowed.as_ref().is_none_or(Result::is_err) {
        return failed_outcome(
            LIVE_TOOL_WEB_SEARCH,
            "domain_not_allowlisted",
            "Web Search",
            "https://html.duckduckgo.com",
            "Egress policy blocks web_search hosts. Add duckduckgo.com (or wikipedia.org) to this bot's allowlist, or switch to Denylist / Unrestricted mode.".to_owned(),
            started,
        );
    }

    let mut results: Vec<(String, String, String)> = Vec::new();
    if ddg_allowed.is_ok() {
        if let Ok((_final_url, html)) = hardened_https_get(
            ddg_url.as_str(),
            policy,
            "text/html,application/xhtml+xml",
            Some("Mozilla/5.0 (compatible; TerminalQ-Research/0.1)"),
        )
        .await
        {
            for (title, url, snippet) in parse_duckduckgo_html_results(&html) {
                if evaluate_url_against_policy(&url, policy, false).is_ok() {
                    results.push((title, url, snippet));
                    if results.len() >= 5 {
                        break;
                    }
                }
            }
        }
    }

    // Fallback to Wikipedia OpenSearch if DuckDuckGo returned no results (only if allowed by policy).
    if results.is_empty() {
        if let (Some(wiki_url), Some(Ok(_))) = (wiki_url_opt, wiki_allowed) {
            if let Ok((_u, body)) =
                hardened_https_get(wiki_url.as_str(), policy, "application/json", None).await
            {
                if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(&body) {
                    let titles = arr.get(1).and_then(Value::as_array);
                    let descs = arr.get(2).and_then(Value::as_array);
                    let urls = arr.get(3).and_then(Value::as_array);
                    if let (Some(ts), Some(us)) = (titles, urls) {
                        for (idx, t) in ts.iter().enumerate() {
                            let title = t.as_str().unwrap_or("").to_owned();
                            let url = us.get(idx).and_then(Value::as_str).unwrap_or("").to_owned();
                            let desc = descs
                                .and_then(|d| d.get(idx))
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_owned();
                            if !title.is_empty()
                                && evaluate_url_against_policy(&url, policy, false).is_ok()
                            {
                                results.push((title, url, desc));
                            }
                        }
                    }
                }
            }
        }
    }

    let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    if results.is_empty() {
        return LiveToolExecutionOutcome {
            tool_id: LIVE_TOOL_WEB_SEARCH.to_owned(),
            ok: true,
            status_code: "no_results".to_owned(),
            source_name: "Web Search".to_owned(),
            source_locator: "https://html.duckduckgo.com/html/".to_owned(),
            summary: format!("No permitted public web results found for '{query}'."),
            content: format!(
                "Web search for '{query}' returned 0 results matching this bot's egress policy."
            ),
            elapsed_ms,
        };
    }

    let mut lines = vec![format!("Live web search results for \"{query}\":")];
    for (idx, (title, url, snippet)) in results.iter().enumerate() {
        lines.push(format!("{}. {} — {}\n   {}", idx + 1, title, url, snippet));
    }
    let first_url = results[0].1.clone();
    LiveToolExecutionOutcome {
        tool_id: LIVE_TOOL_WEB_SEARCH.to_owned(),
        ok: true,
        status_code: "ok".to_owned(),
        source_name: format!("Web Search ({} results)", results.len()),
        source_locator: first_url,
        summary: format!("Found {} live web results for '{query}'.", results.len()),
        content: lines.join("\n"),
        elapsed_ms,
    }
}

async fn execute_web_fetch(
    args: &Value,
    policy: &BotEgressPolicy,
    started: Instant,
) -> LiveToolExecutionOutcome {
    let raw_url = args.get("url").and_then(Value::as_str).unwrap_or("").trim();
    if raw_url.is_empty() {
        return failed_outcome(
            LIVE_TOOL_WEB_FETCH,
            "missing_url",
            "Web Fetch",
            "https://example.invalid",
            "web_fetch requires a 'url' argument.".to_owned(),
            started,
        );
    }

    match hardened_https_get(
        raw_url,
        policy,
        "text/html, text/plain, application/json",
        None,
    )
    .await
    {
        Ok((final_url, body)) => {
            let text = extract_readable_text(&body, MAX_EXTRACTED_PAGE_CHARS);
            let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            LiveToolExecutionOutcome {
                tool_id: LIVE_TOOL_WEB_FETCH.to_owned(),
                ok: true,
                status_code: "ok".to_owned(),
                source_name: Url::parse(&final_url)
                    .ok()
                    .and_then(|u| u.host_str().map(str::to_owned))
                    .unwrap_or_else(|| "Web Page".to_owned()),
                source_locator: final_url.clone(),
                summary: format!("Fetched {} chars from {final_url}.", text.len()),
                content: text,
                elapsed_ms,
            }
        }
        Err(denial) => failed_outcome(
            LIVE_TOOL_WEB_FETCH,
            denial.code,
            "Web Fetch",
            raw_url,
            denial.message,
            started,
        ),
    }
}

/// A multi-session chart's chartPreviousClose predates the entire window.
/// Only use an explicit previous close or the immediately preceding session
/// when the current quote and the last bar share an exchange-local date.
fn prior_session_close(result: &Value) -> Option<f64> {
    let meta = result.get("meta")?;
    if let Some(previous) = meta.get("previousClose").and_then(Value::as_f64) {
        return Some(previous);
    }
    let offset = meta.get("gmtoffset")?.as_i64()?;
    if !(-86400..=86400).contains(&offset) {
        return None;
    }
    let session_day = |ts: &Value| {
        ts.as_i64()?
            .checked_add(offset)
            .map(|t| t.div_euclid(86400))
    };
    let timestamps = result.get("timestamp")?.as_array()?;
    let prices = result.pointer("/indicators/quote/0/close")?.as_array()?;
    let previous = timestamps.len().checked_sub(2)?;
    let day = session_day(meta.get("regularMarketTime")?)?;
    if timestamps.len() != prices.len()
        || session_day(timestamps.last()?)? != day
        || session_day(&timestamps[previous])? >= day
    {
        return None;
    }
    prices[previous].as_f64()
}

pub(crate) fn market_chart_url(symbol: &str, range: &str) -> String {
    format!("https://query1.finance.yahoo.com/v8/finance/chart/{symbol}?interval=1d&range={range}")
}

pub(crate) async fn fetch_market_chart(
    url: &str,
    policy: &BotEgressPolicy,
) -> Result<(String, String), EgressDenial> {
    hardened_https_get(
        url,
        policy,
        "application/json",
        Some("Mozilla/5.0 (compatible; TerminalQ-Quotes/0.1)"),
    )
    .await
}

async fn execute_market_quotes(
    args: &Value,
    policy: &BotEgressPolicy,
    started: Instant,
) -> LiveToolExecutionOutcome {
    let raw_sym = args
        .get("symbol")
        .or_else(|| args.get("ticker"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_uppercase();
    if raw_sym.is_empty()
        || raw_sym.len() > 16
        || !raw_sym
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'^' | b'='))
    {
        return failed_outcome(
            LIVE_TOOL_MARKET_QUOTES,
            "invalid_symbol",
            "Yahoo Finance Quotes",
            "https://query1.finance.yahoo.com",
            "market_quotes requires a valid ticker symbol (e.g. AAPL, PINS, ^TNX).".to_owned(),
            started,
        );
    }

    let url = market_chart_url(&raw_sym, "5d");
    match fetch_market_chart(&url, policy).await {
        Ok((final_url, body)) => {
            let Ok(parsed) = serde_json::from_str::<Value>(&body) else {
                return failed_outcome(
                    LIVE_TOOL_MARKET_QUOTES,
                    "parse_error",
                    "Yahoo Finance Quotes",
                    &final_url,
                    "Market quotes endpoint returned malformed JSON.".to_owned(),
                    started,
                );
            };
            let result = &parsed["chart"]["result"][0];
            let Some(meta) = result.get("meta").filter(|v| v.is_object()) else {
                return failed_outcome(
                    LIVE_TOOL_MARKET_QUOTES,
                    "symbol_not_found",
                    "Yahoo Finance Quotes",
                    &final_url,
                    format!("No market quote found for symbol '{raw_sym}'."),
                    started,
                );
            };
            let price = meta.get("regularMarketPrice").and_then(Value::as_f64);
            let prev = prior_session_close(result);
            let observation = meta
                .get("regularMarketTime")
                .and_then(Value::as_i64)
                .and_then(|t| chrono::DateTime::from_timestamp(t, 0))
                .map(|time| time.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
                .unwrap_or_else(|| "unavailable".to_owned());
            let currency = meta
                .get("currency")
                .and_then(Value::as_str)
                .unwrap_or("(currency unspecified)");
            let exchange = meta
                .get("fullExchangeName")
                .or_else(|| meta.get("exchangeName"))
                .and_then(Value::as_str)
                .unwrap_or("Market");
            let long_name = meta
                .get("longName")
                .or_else(|| meta.get("shortName"))
                .and_then(Value::as_str)
                .unwrap_or(&raw_sym);

            let content = match (price, prev) {
                (Some(p), Some(pc)) if pc > 0.0 => {
                    let delta = p - pc;
                    let pct = (delta / pc) * 100.0;
                    format!(
                        "{long_name} ({raw_sym}) on {exchange}: {p:.2} {currency} (change {delta:+.2}, {pct:+.2}% vs prior close {pc:.2} {currency})."
                    )
                }
                (Some(p), _) => {
                    format!("{long_name} ({raw_sym}) on {exchange}: {p:.2} {currency}.")
                }
                _ => format!(
                    "Quote metadata retrieved for {raw_sym}, but price field was unavailable."
                ),
            };

            let content = format!(
                "{content} Regular market observation time: {observation}. Data may be delayed."
            );
            let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            LiveToolExecutionOutcome {
                tool_id: LIVE_TOOL_MARKET_QUOTES.to_owned(),
                ok: true,
                status_code: "ok".to_owned(),
                source_name: format!("Yahoo Finance ({raw_sym})"),
                source_locator: final_url,
                summary: content.clone(),
                content,
                elapsed_ms,
            }
        }
        Err(denial) => failed_outcome(
            LIVE_TOOL_MARKET_QUOTES,
            denial.code,
            "Yahoo Finance Quotes",
            &url,
            denial.message,
            started,
        ),
    }
}

async fn execute_fred_macro(
    args: &Value,
    policy: &BotEgressPolicy,
    started: Instant,
) -> LiveToolExecutionOutcome {
    let series_id = args
        .get("series_id")
        .or_else(|| args.get("series"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_uppercase();
    if series_id.is_empty()
        || series_id.len() > 32
        || !series_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return failed_outcome(
            LIVE_TOOL_FRED_MACRO,
            "invalid_series_id",
            "FRED Macro Data",
            "https://fred.stlouisfed.org",
            "fred_macro requires a valid FRED series_id (e.g. DGS10, DGS2, FEDFUNDS, CPIAUCSL, UNRATE)."
                .to_owned(),
            started,
        );
    }

    let url = format!("https://fred.stlouisfed.org/graph/fredgraph.csv?id={series_id}");
    match hardened_https_get(&url, policy, "text/csv, text/plain", None).await {
        Ok((final_url, csv)) => {
            let mut obs: Vec<(&str, &str)> = Vec::new();
            for line in csv.lines().skip(1) {
                if let Some((date, val)) = line.split_once(',') {
                    let v = val.trim();
                    if !v.is_empty() && v != "." {
                        obs.push((date.trim(), v));
                    }
                }
            }
            if obs.is_empty() {
                return failed_outcome(
                    LIVE_TOOL_FRED_MACRO,
                    "no_observations",
                    "FRED Macro Data",
                    &final_url,
                    format!("FRED series '{series_id}' returned no valid observations."),
                    started,
                );
            }
            let tail_start = obs.len().saturating_sub(6);
            let recent = &obs[tail_start..];
            let (latest_date, latest_val) = recent[recent.len() - 1];
            let recent_lines: Vec<String> =
                recent.iter().map(|(d, v)| format!("{d}: {v}")).collect();
            let content = format!(
                "FRED series {series_id} latest observation: {latest_val} as of {latest_date}.\nRecent observations:\n{}",
                recent_lines.join("\n")
            );
            let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            LiveToolExecutionOutcome {
                tool_id: LIVE_TOOL_FRED_MACRO.to_owned(),
                ok: true,
                status_code: "ok".to_owned(),
                source_name: format!("FRED ({series_id})"),
                source_locator: final_url,
                summary: format!("FRED {series_id}: {latest_val} ({latest_date})"),
                content,
                elapsed_ms,
            }
        }
        Err(denial) => failed_outcome(
            LIVE_TOOL_FRED_MACRO,
            denial.code,
            "FRED Macro Data",
            &url,
            denial.message,
            started,
        ),
    }
}

async fn execute_sec_edgar(
    args: &Value,
    policy: &BotEgressPolicy,
    started: Instant,
) -> LiveToolExecutionOutcome {
    let ticker = args
        .get("ticker")
        .or_else(|| args.get("symbol"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_uppercase();
    if ticker.is_empty()
        || ticker.len() > 12
        || !ticker
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
    {
        return failed_outcome(
            LIVE_TOOL_SEC_EDGAR,
            "invalid_ticker",
            "SEC EDGAR",
            "https://www.sec.gov",
            "sec_edgar requires a valid US stock ticker (e.g. AAPL, MSFT, PINS).".to_owned(),
            started,
        );
    }

    let sec_ua = Some("TerminalQ-Research/0.1 (research@example.test)");
    let tickers_url = "https://www.sec.gov/files/company_tickers.json";
    let tickers_body =
        match hardened_https_get(tickers_url, policy, "application/json", sec_ua).await {
            Ok((_u, body)) => body,
            Err(denial) => {
                return failed_outcome(
                    LIVE_TOOL_SEC_EDGAR,
                    denial.code,
                    "SEC EDGAR",
                    tickers_url,
                    denial.message,
                    started,
                );
            }
        };

    let Ok(tickers_json) = serde_json::from_str::<Value>(&tickers_body) else {
        return failed_outcome(
            LIVE_TOOL_SEC_EDGAR,
            "parse_error",
            "SEC EDGAR",
            tickers_url,
            "Could not parse SEC company_tickers.json.".to_owned(),
            started,
        );
    };

    let mut found_cik: Option<(u64, String)> = None;
    if let Some(map) = tickers_json.as_object() {
        for entry in map.values() {
            if entry
                .get("ticker")
                .and_then(Value::as_str)
                .is_some_and(|t| t.eq_ignore_ascii_case(&ticker))
            {
                if let Some(cik) = entry.get("cik_str").and_then(Value::as_u64) {
                    let title = entry
                        .get("title")
                        .and_then(Value::as_str)
                        .unwrap_or(&ticker)
                        .to_owned();
                    found_cik = Some((cik, title));
                    break;
                }
            }
        }
    }

    let Some((cik, company_title)) = found_cik else {
        return failed_outcome(
            LIVE_TOOL_SEC_EDGAR,
            "ticker_not_found",
            "SEC EDGAR",
            tickers_url,
            format!("Ticker '{ticker}' was not found in SEC EDGAR company_tickers.json."),
            started,
        );
    };

    let sub_url = format!("https://data.sec.gov/submissions/CIK{cik:010}.json");
    match hardened_https_get(&sub_url, policy, "application/json", sec_ua).await {
        Ok((final_url, sub_body)) => {
            let Ok(sub_json) = serde_json::from_str::<Value>(&sub_body) else {
                return failed_outcome(
                    LIVE_TOOL_SEC_EDGAR,
                    "parse_error",
                    "SEC EDGAR",
                    &final_url,
                    "Could not parse SEC submissions JSON.".to_owned(),
                    started,
                );
            };
            let forms = sub_json
                .pointer("/filings/recent/form")
                .and_then(Value::as_array);
            let dates = sub_json
                .pointer("/filings/recent/filingDate")
                .and_then(Value::as_array);
            let accessions = sub_json
                .pointer("/filings/recent/accessionNumber")
                .and_then(Value::as_array);

            let mut lines = vec![format!(
                "SEC EDGAR recent filings for {company_title} ({ticker}, CIK {cik:010}):"
            )];
            if let (Some(fs), Some(ds)) = (forms, dates) {
                let mut shown = 0usize;
                for (idx, form_val) in fs.iter().enumerate() {
                    let form = form_val.as_str().unwrap_or("");
                    if matches!(form, "10-K" | "10-Q" | "8-K" | "20-F" | "6-K" | "DEF 14A") {
                        let date = ds.get(idx).and_then(Value::as_str).unwrap_or("unknown");
                        let acc = accessions
                            .and_then(|a| a.get(idx))
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        lines.push(format!("- {form} filed {date} (accession {acc})"));
                        shown += 1;
                        if shown >= 8 {
                            break;
                        }
                    }
                }
            }
            let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            LiveToolExecutionOutcome {
                tool_id: LIVE_TOOL_SEC_EDGAR.to_owned(),
                ok: true,
                status_code: "ok".to_owned(),
                source_name: format!("SEC EDGAR ({ticker})"),
                source_locator: final_url,
                summary: format!("Retrieved recent SEC filings for {company_title} ({ticker})."),
                content: lines.join("\n"),
                elapsed_ms,
            }
        }
        Err(denial) => failed_outcome(
            LIVE_TOOL_SEC_EDGAR,
            denial.code,
            "SEC EDGAR",
            &sub_url,
            denial.message,
            started,
        ),
    }
}

fn execute_deterministic_calc(args: &Value, started: Instant) -> LiveToolExecutionOutcome {
    let expr = args
        .get("expression")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if expr.is_empty() {
        return failed_outcome(
            LIVE_TOOL_CALC,
            "missing_expression",
            "Deterministic Calculator",
            "tool://deterministic_calculate",
            "deterministic_calculate requires an 'expression' string.".to_owned(),
            started,
        );
    }
    match eval_safe_arithmetic(expr) {
        Ok(val) => {
            let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            let formatted = format!("{expr} = {val:.6}");
            LiveToolExecutionOutcome {
                tool_id: LIVE_TOOL_CALC.to_owned(),
                ok: true,
                status_code: "ok".to_owned(),
                source_name: "Deterministic Calculator".to_owned(),
                source_locator: "tool://deterministic_calculate".to_owned(),
                summary: formatted.clone(),
                content: formatted,
                elapsed_ms,
            }
        }
        Err(reason) => failed_outcome(
            LIVE_TOOL_CALC,
            "invalid_expression",
            "Deterministic Calculator",
            "tool://deterministic_calculate",
            reason,
            started,
        ),
    }
}

/// Safe recursive-descent arithmetic evaluator (`+`, `-`, `*`, `/`, parentheses).
fn eval_safe_arithmetic(expr: &str) -> Result<f64, String> {
    if expr.len() > 256 {
        return Err("Expression exceeds 256 characters.".to_owned());
    }
    let bytes = expr.as_bytes();
    let mut pos = 0usize;
    let value = parse_add_sub(bytes, &mut pos, 0)?;
    skip_ws(bytes, &mut pos);
    if pos != bytes.len() {
        return Err("Unexpected trailing characters in expression.".to_owned());
    }
    if !value.is_finite() {
        return Err("Calculation resulted in non-finite value.".to_owned());
    }
    Ok(value)
}

fn skip_ws(b: &[u8], pos: &mut usize) {
    while *pos < b.len() && b[*pos].is_ascii_whitespace() {
        *pos += 1;
    }
}

fn parse_add_sub(b: &[u8], pos: &mut usize, depth: usize) -> Result<f64, String> {
    let mut lhs = parse_mul_div(b, pos, depth)?;
    loop {
        skip_ws(b, pos);
        if *pos >= b.len() {
            break;
        }
        match b[*pos] {
            b'+' => {
                *pos += 1;
                lhs += parse_mul_div(b, pos, depth)?;
            }
            b'-' => {
                *pos += 1;
                lhs -= parse_mul_div(b, pos, depth)?;
            }
            _ => break,
        }
    }
    Ok(lhs)
}

fn parse_mul_div(b: &[u8], pos: &mut usize, depth: usize) -> Result<f64, String> {
    let mut lhs = parse_unary(b, pos, depth)?;
    loop {
        skip_ws(b, pos);
        if *pos >= b.len() {
            break;
        }
        match b[*pos] {
            b'*' => {
                *pos += 1;
                lhs *= parse_unary(b, pos, depth)?;
            }
            b'/' => {
                *pos += 1;
                let rhs = parse_unary(b, pos, depth)?;
                if rhs == 0.0 {
                    return Err("Division by zero.".to_owned());
                }
                lhs /= rhs;
            }
            _ => break,
        }
    }
    Ok(lhs)
}

fn parse_unary(b: &[u8], pos: &mut usize, depth: usize) -> Result<f64, String> {
    if depth > 32 {
        return Err("Expression nesting too deep.".to_owned());
    }
    skip_ws(b, pos);
    if *pos < b.len() && b[*pos] == b'-' {
        *pos += 1;
        return Ok(-parse_unary(b, pos, depth + 1)?);
    }
    if *pos < b.len() && b[*pos] == b'+' {
        *pos += 1;
        return parse_unary(b, pos, depth + 1);
    }
    if *pos < b.len() && b[*pos] == b'(' {
        *pos += 1;
        let inner = parse_add_sub(b, pos, depth + 1)?;
        skip_ws(b, pos);
        if *pos >= b.len() || b[*pos] != b')' {
            return Err("Missing closing parenthesis.".to_owned());
        }
        *pos += 1;
        return Ok(inner);
    }
    let start = *pos;
    while *pos < b.len() && (b[*pos].is_ascii_digit() || b[*pos] == b'.') {
        *pos += 1;
    }
    if start == *pos {
        return Err("Expected number or '(' in expression.".to_owned());
    }
    let slice = std::str::from_utf8(&b[start..*pos]).map_err(|_| "Invalid UTF-8".to_owned())?;
    slice
        .parse::<f64>()
        .map_err(|_| format!("Invalid number '{slice}'."))
}

/// Extracts `(title, url, snippet)` entries from DuckDuckGo HTML search markup.
fn parse_duckduckgo_html_results(html: &str) -> Vec<(String, String, String)> {
    let mut results = Vec::new();
    let mut cursor = 0usize;
    while let Some(idx) = html[cursor..].find("result__a") {
        let abs = cursor + idx;
        // Backtrack to `<a` tag start.
        let tag_start = html[..abs].rfind("<a").unwrap_or(abs);
        let Some(tag_end_rel) = html[tag_start..].find("</a>") else {
            break;
        };
        let anchor_html = &html[tag_start..tag_start + tag_end_rel + 4];
        let href = extract_attr(anchor_html, "href").unwrap_or_default();
        let resolved_url = decode_ddg_href(&href);
        let title = strip_html_tags(anchor_html);

        let after_anchor = tag_start + tag_end_rel + 4;
        let window_end = floor_char_boundary(html, (after_anchor + 1200).min(html.len()));
        let snippet_window = &html[after_anchor..window_end];
        let snippet = if let Some(s_idx) = snippet_window.find("result__snippet") {
            let s_slice = &snippet_window[s_idx..];
            if let Some(gt) = s_slice.find('>') {
                let rest = &s_slice[gt + 1..];
                let raw_end = rest
                    .find("</a>")
                    .or_else(|| rest.find("</div>"))
                    .or_else(|| rest.find("</span>"))
                    .unwrap_or_else(|| rest.len().min(300));
                let end = floor_char_boundary(rest, raw_end);
                strip_html_tags(&rest[..end])
            } else {
                String::new()
            }
        } else {
            String::new()
        };

        if !title.is_empty() && resolved_url.starts_with("https://") {
            results.push((title, resolved_url, snippet));
        }
        cursor = after_anchor;
        if results.len() >= 10 {
            break;
        }
    }
    results
}

fn extract_attr(tag: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=\"");
    let start = tag.find(&needle)? + needle.len();
    let end = tag[start..].find('"')? + start;
    Some(decode_basic_entities(&tag[start..end]))
}

fn decode_ddg_href(href: &str) -> String {
    if href.starts_with("https://") {
        return href.to_owned();
    }
    let normalized = if href.starts_with("//") {
        format!("https:{href}")
    } else if href.starts_with('/') {
        format!("https://duckduckgo.com{href}")
    } else {
        return href.to_owned();
    };
    if let Ok(parsed) = Url::parse(&normalized) {
        for (k, v) in parsed.query_pairs() {
            if k == "uddg" {
                return v.into_owned();
            }
        }
    }
    normalized
}

/// Strips HTML tags, scripts, styles, and excessive whitespace into clean readable text.
pub fn extract_readable_text(raw: &str, max_chars: usize) -> String {
    let stripped_blocks = remove_tag_blocks(raw, "script");
    let stripped_blocks = remove_tag_blocks(&stripped_blocks, "style");
    let stripped_blocks = remove_tag_blocks(&stripped_blocks, "noscript");
    let text = strip_html_tags(&stripped_blocks);
    text.chars().take(max_chars).collect()
}

fn remove_tag_blocks(input: &str, tag: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let mut out = String::with_capacity(input.len());
    let mut pos = 0usize;
    while pos < input.len() {
        if let Some(rel_start) = lower[pos..].find(&open) {
            let start = pos + rel_start;
            out.push_str(&input[pos..start]);
            if let Some(rel_end) = lower[start..].find(&close) {
                pos = start + rel_end + close.len();
            } else {
                break;
            }
        } else {
            out.push_str(&input[pos..]);
            break;
        }
    }
    out
}

fn strip_html_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => {
                in_tag = true;
                out.push(' ');
            }
            '>' => {
                in_tag = false;
            }
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    let decoded = decode_basic_entities(&out);
    let mut collapsed = String::with_capacity(decoded.len());
    let mut last_ws = true;
    for ch in decoded.chars() {
        if ch.is_whitespace() {
            if !last_ws {
                collapsed.push(' ');
                last_ws = true;
            }
        } else {
            collapsed.push(ch);
            last_ws = false;
        }
    }
    collapsed.trim().to_owned()
}

fn decode_basic_entities(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ")
}

fn floor_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn price_history_requires_a_separate_grant_internet_and_a_permitted_site() {
        let mut call = PlannedLiveToolCall {
            tool: LIVE_TOOL_MARKET_HISTORY.to_owned(),
            arguments: json!({"symbol": "exmp", "range": "3mo"}),
        };
        let mut tools = BTreeSet::from([LIVE_TOOL_MARKET_QUOTES.to_owned()]);
        let offline = BotEgressPolicy::local_only();
        let restricted = BotEgressPolicy::allowlist(["example.org"]);
        let result = execute_live_tool(&call, &tools, &offline, &[]).await;
        assert_eq!(result.status_code, "tool_not_equipped");
        tools.insert(call.tool.clone());
        for (policy, reason) in [
            (&offline, "internet_disabled"),
            (&restricted, "domain_not_allowlisted"),
        ] {
            let result = execute_live_tool(&call, &tools, policy, &[]).await;
            assert!(!result.ok);
            assert_eq!(result.status_code, reason);
        }
        for args in [
            json!({"symbol":"EXMP", "range":"5y"}),
            json!({"symbol":"BAD TICKER", "range":"1mo"}),
            json!({"symbol":"EXMP", "range":"1mo", "room":"desk"}),
        ] {
            call.arguments = args;
            let result = execute_live_tool(&call, &tools, &offline, &[]).await;
            assert_eq!(result.status_code, "invalid_chart_request");
        }
    }

    #[test]
    fn daily_change_uses_the_previous_trading_session_not_the_start_of_the_chart() {
        let mut result = json!({
            "meta": {"gmtoffset": -18000, "regularMarketTime": 428400, "chartPreviousClose": 28.0},
            "timestamp": [105000, 364000],
            "indicators": {"quote": [{"close": [36.5, null]}]}
        });
        assert_eq!(prior_session_close(&result), Some(36.5));
        result["timestamp"][1] = json!(190000);
        assert_eq!(prior_session_close(&result), None);
        result["meta"]["previousClose"] = json!(32.5);
        assert_eq!(prior_session_close(&result), Some(32.5));
    }

    #[test]
    fn arithmetic_evaluator_handles_financial_expressions_safely() {
        let pct = eval_safe_arithmetic("(125.5 - 100) / 100 * 100").expect("valid");
        assert!((pct - 25.5).abs() < 1e-6);
        assert!(eval_safe_arithmetic("10 / 0").is_err());
        assert!(eval_safe_arithmetic("system('ls')").is_err());
    }

    #[test]
    fn html_extractor_strips_scripts_and_tags() {
        let html = "<html><head><script>alert(1)</script><style>body{color:red}</style></head><body><h1>Macro Brief</h1><p>10Y yield &amp; CPI.</p></body></html>";
        let text = extract_readable_text(html, 500);
        assert_eq!(text, "Macro Brief 10Y yield & CPI.");
    }

    #[test]
    fn ddg_result_parser_decodes_uddg_urls() {
        let sample = r#"<a class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fwww.reuters.com%2Fmarkets%2Fus">Reuters Markets</a><a class="result__snippet">Treasury yields moved higher.</a>"#;
        let parsed = parse_duckduckgo_html_results(sample);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].0, "Reuters Markets");
        assert_eq!(parsed[0].1, "https://www.reuters.com/markets/us");
        assert!(parsed[0].2.contains("Treasury yields"));
    }

    #[test]
    fn ddg_result_parser_handles_multibyte_utf8_at_slice_boundaries_without_panicking() {
        // Place multi-byte UTF-8 characters (`—` = 3 bytes, `€` = 3 bytes) directly across
        // both the 300-byte snippet fallback boundary and the 1200-byte window boundary.
        let snippet_pad = "a".repeat(299) + "—€🚀" + &"b".repeat(50);
        let tail_pad = "x".repeat(900) + "—€🚀" + &"y".repeat(400);
        let html = format!(
            r#"<a class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fsec.gov%2Ftest">Macro — Note</a><div class="result__snippet">{snippet_pad} {tail_pad}"#
        );
        let parsed = parse_duckduckgo_html_results(&html);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].1, "https://sec.gov/test");
        assert!(!parsed[0].2.is_empty());
    }

    #[tokio::test]
    async fn web_search_fails_closed_under_strict_allowlist_without_search_host() {
        let policy = BotEgressPolicy {
            internet_enabled: true,
            mode: crate::bot_egress::EgressMode::Allowlist,
            domains: vec!["sec.gov".to_owned()],
        };
        let outcome = execute_web_search(
            &serde_json::json!({ "query": "private room ticker question" }),
            &policy,
            Instant::now(),
        )
        .await;
        assert!(!outcome.ok);
        assert_eq!(outcome.status_code, "domain_not_allowlisted");
    }
}
