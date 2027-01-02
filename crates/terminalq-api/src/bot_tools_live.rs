//! Live read-only bot tools (`web_search`, `web_fetch`, `market_quotes`, `market_history`,
//! `quant_metrics`, `compare_tickers`, `fred_macro`, `sec_edgar`, `sec_financials`,
//! `sec_insiders`, `sec_filing_section`, `deterministic_calculate`, plus equipped MCPs)
//! and bounded local LLM tool-call planning for `Mode::Live`.
//!
//! Zero paid API keys required: all web and financial lookups use free public
//! read-only endpoints gated strictly by [`crate::bot_egress`].

#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, SecondsFormat, Utc};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::policy::ObjectVisibility;
use terminalq_domain::room::RoomId;
use terminalq_finance::compare::{
    CompareSymbolInput, MAX_COMPARE_SYMBOLS, MIN_COMPARE_SYMBOLS, compare_normalized_base_100,
};
use terminalq_finance::risk::{
    ClosePoint, CorrelationMatrix, MaxDrawdownSummary, RiskMetricResult, TRADING_DAYS_PER_YEAR,
    compute_annualized_volatility, compute_max_drawdown, compute_sharpe_ratio,
    compute_simple_returns_from_bars, compute_sortino_ratio,
};
use terminalq_finance::technicals::{
    DEFAULT_BOLLINGER_PERIOD, DEFAULT_BOLLINGER_STD_DEV, DEFAULT_MACD_FAST, DEFAULT_MACD_SIGNAL,
    DEFAULT_MACD_SLOW, IndicatorSeries, OhlcvBar, PRICE_RETURN_DISCLAIMER, SeriesSummaryStatus,
    SeriesValueStatus, compute_atr, compute_bollinger_bands, compute_ema, compute_macd,
    compute_sma, compute_wilder_rsi,
};
use terminalq_live::adapters::searxng::{
    DEFAULT_MAX_SEARCH_RESULTS, LoopbackSearxngConfig, execute_searxng_search,
};
use terminalq_live::adapters::sec_filings::{
    MAX_SEC_HTML_BYTES, MAX_SEC_XML_BYTES, SecNarrativeSection, extract_8k_item_202,
    extract_10k_10q_section, extract_exhibit_99_1, parse_form4_xml,
};
use terminalq_live::adapters::sec_xbrl::{
    DEFAULT_MAX_COMPANYFACTS_BYTES, NormalizedCompanyFacts, NormalizedFinancialPeriod,
    XbrlMetricValue, normalize_companyfacts_json,
};
use terminalq_live::http_client::{BoundedHttpClient, HttpClientConfig};
use terminalq_live::rate_limit::{
    EgressRateLimiter, RateLimitConfig, SEC_USER_AGENT_ENV_VAR, SecUserAgent, is_sec_gov_host,
    parse_retry_after,
};
use terminalq_runtime::context::{SupplementalEvidenceInput, UntrustedEvidenceKind};
use tokio::time::Instant as TokioInstant;

use crate::bot_egress::{
    BotEgressPolicy, DEFAULT_EGRESS_TOTAL_TIMEOUT, EgressDenial, build_hardened_client_for_target,
    evaluate_url_against_policy,
};
use crate::mcp_bridge::{McpServerConfig, call_mcp_tool, discover_mcp_tools};

pub const LIVE_TOOL_WEB_SEARCH: &str = "web_search";
pub const SEARXNG_URL_ENV_VAR: &str = "TERMINALQ_SEARXNG_URL";
pub const LIVE_TOOL_WEB_FETCH: &str = "web_fetch";
pub const LIVE_TOOL_MARKET_QUOTES: &str = "market_quotes";
pub const LIVE_TOOL_MARKET_HISTORY: &str = "market_history";
pub const LIVE_TOOL_QUANT_METRICS: &str = "quant_metrics";
pub const LIVE_TOOL_COMPARE_TICKERS: &str = "compare_tickers";
pub const LIVE_TOOL_FRED_MACRO: &str = "fred_macro";

/// Default base URL for live Yahoo Finance chart requests.
const YAHOO_FINANCE_BASE_URL: &str = "https://query1.finance.yahoo.com";
pub const LIVE_TOOL_SEC_EDGAR: &str = "sec_edgar";
pub const LIVE_TOOL_SEC_FINANCIALS: &str = "sec_financials";
pub const LIVE_TOOL_SEC_INSIDERS: &str = "sec_insiders";
pub const LIVE_TOOL_SEC_FILING_SECTION: &str = "sec_filing_section";
pub const LIVE_TOOL_CALC: &str = "deterministic_calculate";
pub const LIVE_TOOL_DOCUMENT_RETRIEVE: &str = "document_retrieve";

/// Maximum authorized prior room thesis entries recalled in one workflow or
/// live turn (matches OpenAPI `prior_theses_recalled` `maxItems: 16`).
pub const MAX_RECALLED_PRIOR_THESES: usize = 16;

/// Extracts validated uppercase market ticker symbols from a `/brief` or
/// `/earnings` slash invocation for authorized prior-thesis recall (`T1506`).
///
/// Returns an empty list for ordinary messages, other slash commands, or
/// invalid ticker tokens so recall never triggers unexpectedly.
pub fn extract_slash_thesis_recall_tickers(message: &str) -> Vec<String> {
    let trimmed = message.trim();
    let mut parts = trimmed.split_whitespace();
    let Some(verb) = parts.next() else {
        return Vec::new();
    };
    if !matches!(verb, "/brief" | "/earnings") {
        return Vec::new();
    }
    let mut seen = BTreeSet::new();
    let mut tickers = Vec::new();
    for raw in parts {
        let candidate = raw.trim_matches(|c: char| matches!(c, ',' | ';' | ':' | '(' | ')'));
        if candidate.is_empty() {
            continue;
        }
        if terminalq_store::thesis_journal::validate_ticker(candidate).is_ok()
            && seen.insert(candidate.to_owned())
        {
            tickers.push(candidate.to_owned());
            if tickers.len() >= 5 {
                break;
            }
        } else {
            // Stop at the first non-ticker argument (e.g. freeform focus note).
            break;
        }
    }
    tickers
}

/// Fail-closed authorized prior-thesis recall strictly scoped to `room_id`
/// (`T1506`, PRD-15 `R006`).
///
/// Security invariants:
/// - Queries ONLY `thesis_entries` belonging to `room_id` (never cross-room,
///   never leaking owner-private room entries into shared rooms).
/// - Enforces `04-memory-services` room privacy policy: if `room_privacy_policies`
///   disables `memory_recall_enabled`, returns empty.
/// - Enforces active room membership for `caller_principal_id` and rejects
///   expired rooms.
/// - Excludes `archived` entries and caps output at [`MAX_RECALLED_PRIOR_THESES`].
pub async fn recall_authorized_prior_theses_conn(
    conn: &mut sqlx::SqliteConnection,
    room_id: &str,
    caller_principal_id: &str,
    tickers: &[String],
    now_utc: &str,
) -> Result<Vec<terminalq_store::thesis_journal::ThesisEntry>, sqlx::Error> {
    use sqlx::Row;
    use terminalq_store::thesis_journal::{
        ThesisListFilter, ThesisReviewStatus, list_room_theses_tx, validate_ticker,
    };

    if tickers.is_empty()
        || !terminalq_store::room_lifecycle::is_contract_identifier(room_id)
        || caller_principal_id.trim().is_empty()
    {
        return Ok(Vec::new());
    }

    // 1. Check room status and temporary-room expiry (fail closed).
    let room_row = sqlx::query(
        "SELECT rs.room_status, rs.room_kind, rs.expires_at
         FROM rooms r
         JOIN room_settings rs ON rs.room_id = r.id
         WHERE r.id = ?1
         LIMIT 1",
    )
    .bind(room_id)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(room_row) = room_row else {
        return Ok(Vec::new());
    };
    let room_status: String = room_row.try_get("room_status")?;
    let room_kind: String = room_row.try_get("room_kind")?;
    let expires_at: Option<String> = room_row.try_get("expires_at")?;
    if room_status == "expired" {
        return Ok(Vec::new());
    }
    if room_kind == "temporary" {
        if let Some(exp_raw) = expires_at.as_deref() {
            if let (Ok(exp_dt), Ok(now_dt)) = (
                DateTime::parse_from_rfc3339(exp_raw),
                DateTime::parse_from_rfc3339(now_utc),
            ) {
                if now_dt.with_timezone(&Utc) >= exp_dt.with_timezone(&Utc) {
                    return Ok(Vec::new());
                }
            } else {
                return Ok(Vec::new());
            }
        }
    }

    // 2. Enforce `04-memory-services` room privacy policy (`memory_recall_enabled`).
    // Default when no explicit policy row exists is `true` (matching
    // `load_or_default_room_privacy_policy`).
    let recall_flag: Option<i64> = sqlx::query_scalar(
        "SELECT memory_recall_enabled
         FROM room_privacy_policies
         WHERE room_id = ?1
         LIMIT 1",
    )
    .bind(room_id)
    .fetch_optional(&mut *conn)
    .await?;
    if matches!(recall_flag, Some(0)) {
        return Ok(Vec::new());
    }

    // 3. Enforce active room membership for the initiating principal.
    let member_status: Option<String> = sqlx::query_scalar(
        "SELECT rmd.status
         FROM room_members rm
         JOIN room_member_details rmd
           ON rmd.room_id = rm.room_id AND rmd.principal_id = rm.principal_id
         WHERE rm.room_id = ?1 AND rm.principal_id = ?2
         LIMIT 1",
    )
    .bind(room_id)
    .bind(caller_principal_id)
    .fetch_optional(&mut *conn)
    .await?;
    if member_status.as_deref() != Some("active") {
        return Ok(Vec::new());
    }

    // 4. Fetch room-scoped theses strictly matching the requested ticker(s).
    let mut seen_tickers = BTreeSet::new();
    let mut seen_ids = BTreeSet::new();
    let mut recalled = Vec::new();
    for raw_ticker in tickers {
        if validate_ticker(raw_ticker).is_err() || !seen_tickers.insert(raw_ticker.as_str()) {
            continue;
        }
        let filter = ThesisListFilter {
            ticker: Some(raw_ticker.clone()),
            stance: None,
            due_only: false,
        };
        let list = match list_room_theses_tx(conn, room_id, &filter, now_utc).await {
            Ok(res) => res,
            Err(terminalq_store::thesis_journal::ThesisJournalError::Database(db_err)) => {
                return Err(db_err);
            }
            Err(_) => continue,
        };
        for entry in list.items {
            if entry.review_status == ThesisReviewStatus::Archived {
                continue;
            }
            if entry.room_id != room_id {
                continue;
            }
            if seen_ids.insert(entry.thesis_id.clone()) {
                recalled.push(entry);
                if recalled.len() >= MAX_RECALLED_PRIOR_THESES {
                    return Ok(recalled);
                }
            }
        }
    }
    Ok(recalled)
}

/// Pool wrapper around [`recall_authorized_prior_theses_conn`] that fails
/// closed (returns empty) on database errors.
pub async fn recall_authorized_prior_theses(
    pool: &sqlx::SqlitePool,
    room_id: &str,
    caller_principal_id: &str,
    tickers: &[String],
    now_utc: &str,
) -> Vec<terminalq_store::thesis_journal::ThesisEntry> {
    let Ok(mut conn) = pool.acquire().await else {
        return Vec::new();
    };
    recall_authorized_prior_theses_conn(&mut conn, room_id, caller_principal_id, tickers, now_utc)
        .await
        .unwrap_or_default()
}

/// Formats recalled authorized room theses verbatim as a fenced
/// [`SupplementalEvidenceInput`] for `ContextAssembler` during live `/brief`
/// or `/earnings` turns.
pub fn format_prior_thesis_recall_evidence(
    theses: &[terminalq_store::thesis_journal::ThesisEntry],
    recency_seq: u64,
    room_id: RoomId,
    owner: PrincipalId,
) -> Option<SupplementalEvidenceInput> {
    if theses.is_empty() {
        return None;
    }
    let mut lines = Vec::with_capacity(theses.len() + 2);
    lines.push(
        "[AUTHORIZED PRIOR ROOM THESES — cite verbatim and highlight what changed since prior stance:]"
            .to_owned(),
    );
    for entry in theses.iter().take(MAX_RECALLED_PRIOR_THESES) {
        let ticker_label = entry.ticker.as_deref().unwrap_or("UNSPECIFIED");
        let ref_price = entry
            .reference_price_display
            .as_deref()
            .map(|p| format!(" | reference_price: {p}"))
            .unwrap_or_default();
        lines.push(format!(
            "- [{}] ticker={} | stance={} ({}){} | review_status={} | target_review_at={} | recorded_at={} | invalidation_trigger={} | summary={}",
            entry.thesis_id,
            ticker_label,
            entry.stance.as_str(),
            entry.stance_label,
            ref_price,
            entry.review_status_label,
            entry.target_review_at,
            entry.created_at,
            entry.invalidation_trigger,
            entry.thesis_summary,
        ));
    }
    lines.push(
        "Compare current evidence against each prior stance and invalidation trigger, and state clearly what changed."
            .to_owned(),
    );

    Some(SupplementalEvidenceInput {
        ref_id: format!("prior_thesis_recall_{}", theses[0].thesis_id),
        kind: UntrustedEvidenceKind::ToolResult,
        source_locator: format!("room://{}/theses", room_id.as_str()),
        content: lines.join("\n"),
        visibility: ObjectVisibility::Room { room_id, owner },
        mandatory_marker: None,
        revoked: false,
        recency_seq,
    })
}

/// Caller-scoped local document vault context passed strictly from the server
/// runtime (never from model arguments or untrusted inputs).
#[derive(Debug, Clone)]
pub struct LocalDocumentToolContext {
    pub pool: sqlx::SqlitePool,
    pub room_id: String,
    pub caller_principal_id: String,
    pub allow_owner_private: bool,
    pub history_visible_from_seq: u64,
}

/// Default base URLs for live SEC EDGAR requests.
const SEC_WWW_BASE_URL: &str = "https://www.sec.gov";
const SEC_DATA_BASE_URL: &str = "https://data.sec.gov";
/// Maximum byte size for SEC JSON metadata endpoints (`company_tickers.json`, `submissions`).
const MAX_SEC_METADATA_BYTES: usize = 4 * 1024 * 1024;
/// Maximum byte size for SEC filing directory `index.json`.
const MAX_SEC_INDEX_JSON_BYTES: usize = 1024 * 1024;
/// Default and bounded `max_chars` for `sec_filing_section` excerpts.
const DEFAULT_FILING_SECTION_MAX_CHARS: usize = 4_000;
const MIN_FILING_SECTION_MAX_CHARS: usize = 256;
const MAX_FILING_SECTION_MAX_CHARS: usize = 12_000;
/// Default and max number of Form 4 filings fetched per `sec_insiders` call.
const DEFAULT_INSIDER_LIMIT: usize = 5;
const MAX_INSIDER_LIMIT: usize = 10;

/// Process-wide conservative rate limiter shared across all `*.sec.gov` calls (`4 req/s` default).
fn sec_rate_limiter() -> &'static EgressRateLimiter {
    static LIMITER: OnceLock<EgressRateLimiter> = OnceLock::new();
    LIMITER.get_or_init(|| {
        EgressRateLimiter::new(RateLimitConfig::default())
            .expect("default RateLimitConfig must validate")
    })
}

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
    if has_internet && enabled_tools.contains(LIVE_TOOL_QUANT_METRICS) {
        descriptors.push(
            r#"- quant_metrics: Compute server-side technical indicators (SMA-20/50, EMA-12/26, Wilder RSI-14, MACD 12/26/9, Bollinger Bands 20/2.0, ATR-14) and risk statistics (annualized volatility, max drawdown, Sharpe, Sortino) from daily Yahoo Finance OHLCV bars. Use range 1mo, 3mo, 6mo or 1y (default 3mo) and optional finite risk_free_annual_rate (default 0.0). Args: {"symbol":"AAPL","range":"3mo","risk_free_annual_rate":0.0}"#.to_owned(),
        );
    }
    if has_internet && enabled_tools.contains(LIVE_TOOL_COMPARE_TICKERS) {
        descriptors.push(
            r#"- compare_tickers: Align 2 to 5 stock/ETF tickers on shared trading sessions, index each to 100.0, and compute returns, volatility, max drawdown, Sharpe, Sortino, optional benchmark beta, and pairwise correlation matrix from Yahoo Finance. Use range 1mo, 3mo, 6mo or 1y (default 3mo), optional finite risk_free_annual_rate (default 0.0), and optional benchmark_symbol (must be included in symbols). Args: {"symbols":["NVDA","AMD","SPY"],"range":"3mo","risk_free_annual_rate":0.0,"benchmark_symbol":"SPY"}"#.to_owned(),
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
    if has_internet && enabled_tools.contains(LIVE_TOOL_SEC_FINANCIALS) {
        descriptors.push(
            r#"- sec_financials: Fetch normalized SEC EDGAR XBRL companyfacts financial statements (annual, quarterly, TTM revenue, margins, FCF, cash/debt, diluted shares with accession citations). Args: {"ticker": "AAPL"}"#.to_owned(),
        );
    }
    if has_internet && enabled_tools.contains(LIVE_TOOL_SEC_INSIDERS) {
        descriptors.push(
            r#"- sec_insiders: Fetch and parse recent SEC Form 4 insider acquisition/disposition filings (transaction codes, derivative flags, shares, prices). Args: {"ticker": "AAPL", "limit": 5}"#.to_owned(),
        );
    }
    if has_internet && enabled_tools.contains(LIVE_TOOL_SEC_FILING_SECTION) {
        descriptors.push(
            r#"- sec_filing_section: Extract a bounded narrative section from the latest matching SEC filing. section must be one of 8k_item_202, 8k_exhibit_99_1, 10k_item_1a, 10k_item_7, 10q_item_2, 10q_item_1a. Args: {"ticker": "AAPL", "section": "10k_item_7", "max_chars": 4000}"#.to_owned(),
        );
    }
    if enabled_tools.contains(LIVE_TOOL_CALC) {
        descriptors.push(
            r#"- deterministic_calculate: Evaluate arithmetic or financial calculation. Args: {"expression": "(105 - 100) / 100 * 100"}"#.to_owned(),
        );
    }
    if enabled_tools.contains(LIVE_TOOL_DOCUMENT_RETRIEVE) {
        descriptors.push(
            r#"- document_retrieve: Search attached local room documents (PDFs, CSVs, Markdown, text) via SQLite FTS5 BM25 returning verbatim quotes with page/row citations and license_class="user_supplied". Args: {"query": "gross margin guidance", "limit": 5}"#.to_owned(),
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
    execute_live_tool_with_context(call, enabled_tools, egress_policy, mcps, None).await
}

/// Variant of [`execute_live_tool`] that also carries server-authoritative
/// local document vault authorization context for `document_retrieve`.
pub async fn execute_live_tool_with_context(
    call: &PlannedLiveToolCall,
    enabled_tools: &BTreeSet<String>,
    egress_policy: &BotEgressPolicy,
    mcps: &[McpServerConfig],
    local_doc_ctx: Option<&LocalDocumentToolContext>,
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
                    YAHOO_FINANCE_BASE_URL,
                    denial.message,
                    started,
                ),
            }
        }
        LIVE_TOOL_QUANT_METRICS => {
            execute_quant_metrics(&call.arguments, egress_policy, started).await
        }
        LIVE_TOOL_COMPARE_TICKERS => {
            execute_compare_tickers(&call.arguments, egress_policy, started).await
        }
        LIVE_TOOL_FRED_MACRO => execute_fred_macro(&call.arguments, egress_policy, started).await,
        LIVE_TOOL_SEC_EDGAR => execute_sec_edgar(&call.arguments, egress_policy, started).await,
        LIVE_TOOL_SEC_FINANCIALS => {
            execute_sec_financials(&call.arguments, egress_policy, started).await
        }
        LIVE_TOOL_SEC_INSIDERS => {
            execute_sec_insiders(&call.arguments, egress_policy, started).await
        }
        LIVE_TOOL_SEC_FILING_SECTION => {
            execute_sec_filing_section(&call.arguments, egress_policy, started).await
        }
        LIVE_TOOL_CALC => execute_deterministic_calc(&call.arguments, started),
        LIVE_TOOL_DOCUMENT_RETRIEVE => {
            execute_document_retrieve(&call.arguments, local_doc_ctx, started).await
        }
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

async fn execute_document_retrieve(
    arguments: &serde_json::Value,
    local_doc_ctx: Option<&LocalDocumentToolContext>,
    started: Instant,
) -> LiveToolExecutionOutcome {
    let Some(ctx) = local_doc_ctx else {
        return failed_outcome(
            LIVE_TOOL_DOCUMENT_RETRIEVE,
            "vault_context_unavailable",
            "Local Document Vault",
            "tool://document_retrieve",
            "Local document vault context is not available for this turn.".to_owned(),
            started,
        );
    };
    let query = arguments
        .get("query")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if query.is_empty() {
        return failed_outcome(
            LIVE_TOOL_DOCUMENT_RETRIEVE,
            "missing_query",
            "Local Document Vault",
            "tool://document_retrieve",
            "Argument 'query' is required for document_retrieve.".to_owned(),
            started,
        );
    }
    let limit = arguments
        .get("limit")
        .and_then(serde_json::Value::as_u64)
        .map(|v| usize::try_from(v).unwrap_or(10))
        .unwrap_or(5)
        .clamp(1, 20);
    let hits = match terminalq_store::document_search::search_document_chunks(
        &ctx.pool,
        &terminalq_store::document_search::DocumentSearchQuery {
            room_id: ctx.room_id.clone(),
            caller_principal_id: ctx.caller_principal_id.clone(),
            allow_owner_private: ctx.allow_owner_private,
            history_visible_from_seq: ctx.history_visible_from_seq,
            document_id: None,
            page_or_row: None,
            query: query.to_owned(),
            limit,
        },
    )
    .await
    {
        Ok(h) => h,
        Err(_) => {
            return failed_outcome(
                LIVE_TOOL_DOCUMENT_RETRIEVE,
                "document_search_error",
                "Local Document Vault",
                "tool://document_retrieve",
                "Local document search is temporarily unavailable.".to_owned(),
                started,
            );
        }
    };
    if hits.is_empty() {
        return LiveToolExecutionOutcome {
            tool_id: LIVE_TOOL_DOCUMENT_RETRIEVE.to_owned(),
            ok: true,
            status_code: "no_hits".to_owned(),
            source_name: "Local Document Vault".to_owned(),
            source_locator: "tool://document_retrieve".to_owned(),
            summary: format!("No authorized document excerpts matched '{query}'."),
            content: format!(
                "No authorized document excerpts matched '{query}' (license_class: user_supplied)."
            ),
            elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        };
    }

    let first_prefix = hits[0].kind.locator_prefix();
    let primary_locator = format!(
        "{}#{first_prefix}{}",
        hits[0].document_id, hits[0].page_or_row
    );
    let mut lines = Vec::with_capacity(hits.len());
    for hit in &hits {
        let prefix = hit.kind.locator_prefix();
        let cite = format!("{}#{prefix}{}", hit.document_id, hit.page_or_row);
        lines.push(format!(
            "- [{cite}] {} ({}, scope={}, license_class={}): {}",
            hit.filename,
            hit.kind.locator_label(hit.page_or_row),
            hit.scope.as_str(),
            hit.license_class,
            hit.text.chars().take(1_200).collect::<String>(),
        ));
    }
    LiveToolExecutionOutcome {
        tool_id: LIVE_TOOL_DOCUMENT_RETRIEVE.to_owned(),
        ok: true,
        status_code: "ok".to_owned(),
        source_name: format!("Local Document Vault ({})", hits[0].filename),
        source_locator: primary_locator,
        summary: format!(
            "Found {} authorized document excerpt(s) for '{query}' (license_class=user_supplied).",
            hits.len()
        ),
        content: lines.join("\n"),
        elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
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
    hardened_http_get(raw_url, policy, accept, user_agent, false).await
}

async fn hardened_http_get(
    raw_url: &str,
    policy: &BotEgressPolicy,
    accept: &str,
    user_agent: Option<&str>,
    allow_loopback: bool,
) -> Result<(String, String), EgressDenial> {
    let mut current_url = raw_url.to_owned();
    for _hop in 0..=MAX_VALIDATED_REDIRECTS {
        let target = evaluate_url_against_policy(&current_url, policy, allow_loopback)?;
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

fn resolve_searxng_config_from_raw(
    raw: Option<&str>,
    started: Instant,
) -> Result<Option<LoopbackSearxngConfig>, Box<LiveToolExecutionOutcome>> {
    let Some(val) = raw else {
        return Ok(None);
    };
    let trimmed = val.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    // Parse up to SearXNG's full cap (25) so per-bot egress filtering does
    // not hide permitted results that appear after disallowed ones.
    LoopbackSearxngConfig::parse(trimmed, 25)
        .map(Some)
        .map_err(|err| {
            Box::new(failed_outcome(
                LIVE_TOOL_WEB_SEARCH,
                "searxng_endpoint_invalid",
                "SearXNG (loopback)",
                "http://127.0.0.1",
                format!(
                    "Invalid {SEARXNG_URL_ENV_VAR} configuration (loopback IP http://127.0.0.1 or http://[::1] only): {err}"
                ),
                started,
            ))
        })
}

async fn execute_web_search(
    args: &Value,
    policy: &BotEgressPolicy,
    started: Instant,
) -> LiveToolExecutionOutcome {
    let raw = std::env::var(SEARXNG_URL_ENV_VAR).ok();
    execute_web_search_with_searxng(args, policy, raw.as_deref(), started).await
}

async fn execute_web_search_with_searxng(
    args: &Value,
    policy: &BotEgressPolicy,
    searxng_raw: Option<&str>,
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

    // Opt-in loopback-only SearXNG meta-search takes priority when configured,
    // failing closed on any non-loopback or disallowed URL with zero outbound calls.
    match resolve_searxng_config_from_raw(searxng_raw, started) {
        Err(outcome) => return *outcome,
        Ok(Some(searxng_cfg)) => {
            let http = match BoundedHttpClient::new(HttpClientConfig::default()) {
                Ok(client) => client,
                Err(err) => {
                    return failed_outcome(
                        LIVE_TOOL_WEB_SEARCH,
                        "searxng_client_error",
                        "SearXNG (loopback)",
                        searxng_cfg.base_url().as_str(),
                        format!("Failed to initialize loopback HTTP client: {err}"),
                        started,
                    );
                }
            };
            return match execute_searxng_search(&searxng_cfg, &http, query).await {
                Ok(resp) => {
                    let allowed_results: Vec<_> = resp
                        .results
                        .into_iter()
                        .filter(|item| {
                            evaluate_url_against_policy(&item.url, policy, false).is_ok()
                        })
                        .take(DEFAULT_MAX_SEARCH_RESULTS)
                        .collect();
                    let elapsed_ms =
                        u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
                    if allowed_results.is_empty() {
                        LiveToolExecutionOutcome {
                            tool_id: LIVE_TOOL_WEB_SEARCH.to_owned(),
                            ok: true,
                            status_code: "no_results".to_owned(),
                            source_name: "SearXNG (loopback)".to_owned(),
                            source_locator: searxng_cfg.base_url().as_str().to_owned(),
                            summary: format!(
                                "No permitted loopback SearXNG results found for '{query}'."
                            ),
                            content: format!(
                                "Loopback SearXNG search for '{query}' returned 0 results matching this bot's egress policy."
                            ),
                            elapsed_ms,
                        }
                    } else {
                        let mut lines = vec![format!(
                            "Loopback SearXNG search results for \"{query}\" ({}):",
                            resp.attribution_text
                        )];
                        for (idx, item) in allowed_results.iter().enumerate() {
                            lines.push(format!(
                                "{}. {} — {}\n   {}",
                                idx + 1,
                                item.title,
                                item.url,
                                item.snippet
                            ));
                        }
                        let first_url = allowed_results[0].url.clone();
                        LiveToolExecutionOutcome {
                            tool_id: LIVE_TOOL_WEB_SEARCH.to_owned(),
                            ok: true,
                            status_code: "ok".to_owned(),
                            source_name: format!(
                                "SearXNG (loopback, {} results)",
                                allowed_results.len()
                            ),
                            source_locator: first_url,
                            summary: format!(
                                "Found {} loopback SearXNG results for '{query}'.",
                                allowed_results.len()
                            ),
                            content: lines.join("\n"),
                            elapsed_ms,
                        }
                    }
                }
                Err(err) => failed_outcome(
                    LIVE_TOOL_WEB_SEARCH,
                    "searxng_request_failed",
                    "SearXNG (loopback)",
                    searxng_cfg.base_url().as_str(),
                    format!("Loopback SearXNG query failed: {err}"),
                    started,
                ),
            };
        }
        Ok(None) => {}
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
    market_chart_url_with_base(YAHOO_FINANCE_BASE_URL, symbol, range)
}

fn market_chart_url_with_base(base: &str, symbol: &str, range: &str) -> String {
    let trimmed_base = base.trim_end_matches('/');
    format!("{trimmed_base}/v8/finance/chart/{symbol}?interval=1d&range={range}")
}

pub(crate) async fn fetch_market_chart(
    url: &str,
    policy: &BotEgressPolicy,
) -> Result<(String, String), EgressDenial> {
    fetch_market_chart_with_policy(url, policy, false).await
}

async fn fetch_market_chart_with_policy(
    url: &str,
    policy: &BotEgressPolicy,
    allow_loopback: bool,
) -> Result<(String, String), EgressDenial> {
    hardened_http_get(
        url,
        policy,
        "application/json",
        Some("Mozilla/5.0 (compatible; TerminalQ-Quotes/0.1)"),
        allow_loopback,
    )
    .await
}

struct ParsedYahooOhlcv {
    currency: String,
    name: Option<String>,
    precision: usize,
    omitted_incomplete_sessions: usize,
    bars: Vec<OhlcvBar>,
}

fn validate_quant_symbol(raw: &str) -> Result<String, &'static str> {
    let symbol = raw.trim().to_ascii_uppercase();
    if symbol.is_empty()
        || symbol.len() > 16
        || !symbol
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        || !symbol
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-'))
    {
        return Err("Provide a valid stock or ETF ticker symbol (1-16 chars, A-Z/0-9/./-).");
    }
    Ok(symbol)
}

fn parse_quant_range(args: &Value) -> Result<&'static str, String> {
    match args.get("range") {
        None | Some(Value::Null) => Ok("3mo"),
        Some(Value::String(raw)) => match raw.trim() {
            "1mo" => Ok("1mo"),
            "3mo" => Ok("3mo"),
            "6mo" => Ok("6mo"),
            "1y" => Ok("1y"),
            _ => Err("range must be one of: 1mo, 3mo, 6mo, 1y.".to_owned()),
        },
        Some(_) => Err("range must be a string (1mo, 3mo, 6mo, or 1y).".to_owned()),
    }
}

fn parse_risk_free_annual_rate(args: &Value) -> Result<f64, String> {
    match args.get("risk_free_annual_rate") {
        None | Some(Value::Null) => Ok(0.0),
        Some(Value::Number(num)) => num
            .as_f64()
            .filter(|v| v.is_finite())
            .ok_or_else(|| "risk_free_annual_rate must be a finite number.".to_owned()),
        Some(_) => Err("risk_free_annual_rate must be a finite number.".to_owned()),
    }
}

fn parse_compare_symbols(args: &Value) -> Result<Vec<String>, String> {
    let Some(arr) = args.get("symbols").and_then(Value::as_array) else {
        return Err("compare_tickers requires a 'symbols' array of 2 to 5 tickers.".to_owned());
    };
    if arr.len() < MIN_COMPARE_SYMBOLS || arr.len() > MAX_COMPARE_SYMBOLS {
        return Err(format!(
            "compare_tickers requires between {MIN_COMPARE_SYMBOLS} and {MAX_COMPARE_SYMBOLS} symbols."
        ));
    }
    let mut deduped = Vec::with_capacity(arr.len());
    for entry in arr {
        let Some(raw) = entry.as_str() else {
            return Err("Each entry in 'symbols' must be a ticker string.".to_owned());
        };
        let sym = validate_quant_symbol(raw).map_err(str::to_owned)?;
        if !deduped.contains(&sym) {
            deduped.push(sym);
        }
    }
    if deduped.len() < MIN_COMPARE_SYMBOLS {
        return Err(format!(
            "compare_tickers requires at least {MIN_COMPARE_SYMBOLS} distinct symbols."
        ));
    }
    Ok(deduped)
}

fn parse_benchmark_symbol(args: &Value, symbols: &[String]) -> Result<Option<String>, String> {
    match args.get("benchmark_symbol") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(raw)) => {
            let sym = validate_quant_symbol(raw).map_err(str::to_owned)?;
            if !symbols.contains(&sym) {
                return Err(format!(
                    "benchmark_symbol '{sym}' must match one of the compared symbols."
                ));
            }
            Ok(Some(sym))
        }
        Some(_) => Err("benchmark_symbol must be a ticker string.".to_owned()),
    }
}

fn parse_yahoo_ohlcv_bars(
    symbol: &str,
    range: &str,
    body: &str,
    fetched: DateTime<Utc>,
) -> Result<ParsedYahooOhlcv, String> {
    serde_json::from_str::<crate::routes::StrictNoDuplicateKeys>(body).map_err(|_| {
        "Yahoo Finance chart response contained invalid or duplicate JSON keys.".to_owned()
    })?;
    let data: Value = serde_json::from_str(body)
        .map_err(|_| "Yahoo Finance chart response was malformed JSON.".to_owned())?;
    let chart = &data["chart"];
    if !chart.get("error").is_some_and(Value::is_null) {
        return Err("Yahoo Finance chart response reported an upstream error.".to_owned());
    }
    let result = chart["result"]
        .as_array()
        .ok_or_else(|| "Yahoo Finance chart response lacked result array.".to_owned())?;
    let [series] = result.as_slice() else {
        return Err(format!("No chart series returned for symbol '{symbol}'."));
    };
    let meta = &series["meta"];
    if meta["symbol"]
        .as_str()
        .is_none_or(|s| !s.eq_ignore_ascii_case(symbol))
    {
        return Err(format!(
            "Yahoo Finance chart symbol did not match requested '{symbol}'."
        ));
    }
    if meta["range"].as_str() != Some(range) {
        return Err(format!(
            "Yahoo Finance chart range did not match requested '{range}'."
        ));
    }
    if meta["dataGranularity"].as_str() != Some("1d") {
        return Err("Yahoo Finance chart response did not provide 1d daily bars.".to_owned());
    }
    if !meta["instrumentType"]
        .as_str()
        .is_some_and(|t| matches!(t, "EQUITY" | "ETF"))
    {
        return Err(format!(
            "Symbol '{symbol}' is not a supported EQUITY or ETF series."
        ));
    }
    let currency_raw = meta["currency"]
        .as_str()
        .ok_or_else(|| "Yahoo Finance chart response lacked currency metadata.".to_owned())?;
    if currency_raw.len() != 3 || !currency_raw.bytes().all(|b| b.is_ascii_alphabetic()) {
        return Err("Yahoo Finance chart response contained invalid currency code.".to_owned());
    }
    let currency = currency_raw.to_owned();
    let offset = meta["gmtoffset"]
        .as_i64()
        .filter(|o| (-43_200..=50_400).contains(o))
        .ok_or_else(|| "Yahoo Finance chart response lacked valid gmtoffset.".to_owned())?;
    let precision = meta["priceHint"]
        .as_u64()
        .and_then(|v| usize::try_from(v).ok())
        .map(|v| v.clamp(2, 8))
        .unwrap_or(2);
    let name = meta
        .get("longName")
        .or_else(|| meta.get("shortName"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let times = series["timestamp"]
        .as_array()
        .ok_or_else(|| "Yahoo Finance chart response lacked timestamp array.".to_owned())?;
    let quotes = &series["indicators"]["quote"][0];
    if !(1..=370).contains(&times.len()) {
        return Err("Yahoo Finance chart response returned an out-of-range bar count.".to_owned());
    }
    for field in ["open", "high", "low", "close", "volume"] {
        if quotes[field].as_array().map(Vec::len) != Some(times.len()) {
            return Err(format!(
                "Yahoo Finance chart response column '{field}' length did not match timestamps."
            ));
        }
    }

    let round_price = |raw: &Value| -> Result<f64, String> {
        let number = raw
            .as_f64()
            .filter(|n| n.is_finite() && *n > 0.0 && *n < 1e12)
            .ok_or_else(|| {
                "Yahoo Finance chart contained non-positive or non-finite price.".to_owned()
            })?;
        format!("{number:.precision$}")
            .parse::<f64>()
            .ok()
            .filter(|n| n.is_finite() && *n > 0.0 && *n < 1e12)
            .ok_or_else(|| "Rounded OHLC price was out of valid finite range.".to_owned())
    };

    let mut bars = Vec::with_capacity(times.len());
    let mut previous_day = None;
    for (slot, timestamp) in times.iter().enumerate() {
        let seconds = timestamp
            .as_i64()
            .filter(|&s| s >= 0 && s <= fetched.timestamp())
            .ok_or_else(|| {
                "Yahoo Finance chart contained invalid or future timestamp.".to_owned()
            })?;
        let shifted = seconds
            .checked_add(offset)
            .ok_or_else(|| "Timestamp offset overflow.".to_owned())?;
        let date = DateTime::from_timestamp(shifted, 0)
            .ok_or_else(|| "Timestamp could not be converted to UTC date.".to_owned())?
            .date_naive();
        if previous_day >= Some(date) {
            return Err("Yahoo Finance chart dates were not strictly ascending.".to_owned());
        }
        previous_day = Some(date);

        let raw_ohlc = ["open", "high", "low", "close"].map(|field| &quotes[field][slot]);
        if raw_ohlc.iter().any(|v| v.is_null()) {
            continue;
        }
        let open = round_price(raw_ohlc[0])?;
        let high = round_price(raw_ohlc[1])?;
        let low = round_price(raw_ohlc[2])?;
        let close = round_price(raw_ohlc[3])?;
        let volume = match &quotes["volume"][slot] {
            Value::Null => None,
            v => {
                let vol = v
                    .as_f64()
                    .filter(|n| n.is_finite() && *n >= 0.0)
                    .ok_or_else(|| "Yahoo Finance chart contained invalid volume.".to_owned())?;
                Some(vol)
            }
        };
        let bar = OhlcvBar::new(
            date.format("%Y-%m-%d").to_string(),
            open,
            high,
            low,
            close,
            volume,
        )
        .map_err(|err| format!("Invalid OHLCV bar for {symbol}: {err}"))?;
        bars.push(bar);
    }

    if bars.is_empty() {
        return Err(format!(
            "Yahoo Finance returned no complete daily OHLCV bars for '{symbol}'."
        ));
    }

    let omitted_incomplete_sessions = times.len().saturating_sub(bars.len());
    Ok(ParsedYahooOhlcv {
        currency,
        name,
        precision,
        omitted_incomplete_sessions,
        bars,
    })
}

fn format_scalar_indicator_line(
    label: &str,
    series: &IndicatorSeries<f64>,
    precision: usize,
) -> String {
    let latest = series.points.last().map(|p| (&p.date, &p.outcome));
    let value_str = match latest {
        Some((date, SeriesValueStatus::Available { value })) => {
            format!("{value:.precision$} as of {date} ({})", series.currency)
        }
        Some((_, SeriesValueStatus::InsufficientData { required, actual })) => {
            format!("insufficient_data (required {required}, actual {actual})")
        }
        Some((_, SeriesValueStatus::Unavailable { reason })) => {
            format!("unavailable ({reason})")
        }
        None => "insufficient_data (0 bars)".to_owned(),
    };
    let summary_note = match &series.summary {
        SeriesSummaryStatus::Available {
            available_points,
            warmup_points,
        } => format!(" [{available_points} pts, {warmup_points} warmup]"),
        SeriesSummaryStatus::InsufficientData { .. } | SeriesSummaryStatus::Unavailable { .. } => {
            String::new()
        }
    };
    format!(
        "- {label} [{}]: {value_str}{summary_note}",
        series.formula_id
    )
}

fn format_risk_scalar_line(label: &str, result: &RiskMetricResult<f64>, as_pct: bool) -> String {
    let status_text = match &result.outcome {
        SeriesValueStatus::Available { value } if as_pct => format!("{:.2}%", value * 100.0),
        SeriesValueStatus::Available { value } => format!("{value:.4}"),
        SeriesValueStatus::InsufficientData { required, actual } => {
            format!("insufficient_data (required {required}, actual {actual})")
        }
        SeriesValueStatus::Unavailable { reason } => format!("unavailable ({reason})"),
    };
    format!("- {label} [{}]: {status_text}", result.formula_id)
}

fn format_max_drawdown_line(result: &RiskMetricResult<MaxDrawdownSummary>) -> String {
    let status_text = match &result.outcome {
        SeriesValueStatus::Available { value } => {
            let rec = value
                .recovery_date
                .as_deref()
                .unwrap_or("unrecovered in window");
            format!(
                "{:.2}% (peak {} on {} to trough {} on {}; recovery: {rec})",
                value.max_drawdown_pct,
                value.peak_close,
                value.peak_date,
                value.trough_close,
                value.trough_date
            )
        }
        SeriesValueStatus::InsufficientData { required, actual } => {
            format!("insufficient_data (required {required}, actual {actual})")
        }
        SeriesValueStatus::Unavailable { reason } => format!("unavailable ({reason})"),
    };
    format!("- Max Drawdown [{}]: {status_text}", result.formula_id)
}

async fn execute_quant_metrics(
    args: &Value,
    policy: &BotEgressPolicy,
    started: Instant,
) -> LiveToolExecutionOutcome {
    execute_quant_metrics_with_base(args, policy, YAHOO_FINANCE_BASE_URL, false, started).await
}

async fn execute_quant_metrics_with_base(
    args: &Value,
    policy: &BotEgressPolicy,
    base_url: &str,
    allow_loopback: bool,
    started: Instant,
) -> LiveToolExecutionOutcome {
    let raw_symbol = args
        .get("symbol")
        .or_else(|| args.get("ticker"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let symbol = match validate_quant_symbol(raw_symbol) {
        Ok(s) => s,
        Err(msg) => {
            return failed_outcome(
                LIVE_TOOL_QUANT_METRICS,
                "invalid_symbol",
                "TerminalQ Quant",
                base_url,
                msg.to_owned(),
                started,
            );
        }
    };
    let range = match parse_quant_range(args) {
        Ok(r) => r,
        Err(msg) => {
            return failed_outcome(
                LIVE_TOOL_QUANT_METRICS,
                "invalid_range",
                "TerminalQ Quant",
                base_url,
                msg,
                started,
            );
        }
    };
    let risk_free_annual_rate = match parse_risk_free_annual_rate(args) {
        Ok(r) => r,
        Err(msg) => {
            return failed_outcome(
                LIVE_TOOL_QUANT_METRICS,
                "invalid_risk_free_rate",
                "TerminalQ Quant",
                base_url,
                msg,
                started,
            );
        }
    };

    let url = market_chart_url_with_base(base_url, &symbol, range);
    let (final_url, body) = match fetch_market_chart_with_policy(&url, policy, allow_loopback).await
    {
        Ok(v) => v,
        Err(denial) => {
            return failed_outcome(
                LIVE_TOOL_QUANT_METRICS,
                denial.code,
                "Yahoo Finance",
                &url,
                denial.message,
                started,
            );
        }
    };

    let fetched = DateTime::<Utc>::from(SystemTime::now());
    let parsed = match parse_yahoo_ohlcv_bars(&symbol, range, &body, fetched) {
        Ok(p) => p,
        Err(msg) => {
            return failed_outcome(
                LIVE_TOOL_QUANT_METRICS,
                "history_unavailable",
                "Yahoo Finance",
                &final_url,
                msg,
                started,
            );
        }
    };

    let bars = &parsed.bars;
    let currency = &parsed.currency;
    let precision = parsed.precision;
    let window_start = bars[0].date.as_str();
    let window_end = bars[bars.len() - 1].date.as_str();

    let compute_res = (|| -> Result<String, terminalq_finance::technicals::QuantError> {
        let sma_20 = compute_sma(bars, 20, currency)?;
        let sma_50 = compute_sma(bars, 50, currency)?;
        let ema_12 = compute_ema(bars, 12, currency)?;
        let ema_26 = compute_ema(bars, 26, currency)?;
        let rsi_14 = compute_wilder_rsi(bars, 14, currency)?;
        let macd = compute_macd(
            bars,
            DEFAULT_MACD_FAST,
            DEFAULT_MACD_SLOW,
            DEFAULT_MACD_SIGNAL,
            currency,
        )?;
        let bollinger = compute_bollinger_bands(
            bars,
            DEFAULT_BOLLINGER_PERIOD,
            DEFAULT_BOLLINGER_STD_DEV,
            currency,
        )?;
        let atr_14 = compute_atr(bars, 14, currency)?;

        let return_points = compute_simple_returns_from_bars(bars)?;
        let returns: Vec<f64> = return_points.iter().map(|r| r.value).collect();
        let close_points: Vec<ClosePoint> = bars
            .iter()
            .map(|b| ClosePoint::new(&b.date, b.close))
            .collect::<Result<Vec<_>, _>>()?;

        let vol = compute_annualized_volatility(&returns, TRADING_DAYS_PER_YEAR)?
            .with_window(window_start, window_end)
            .with_currency(currency);
        let mdd = compute_max_drawdown(&close_points)?
            .with_window(window_start, window_end)
            .with_currency(currency);
        let sharpe = compute_sharpe_ratio(&returns, risk_free_annual_rate, TRADING_DAYS_PER_YEAR)?
            .with_window(window_start, window_end)
            .with_currency(currency);
        let sortino =
            compute_sortino_ratio(&returns, risk_free_annual_rate, TRADING_DAYS_PER_YEAR)?
                .with_window(window_start, window_end)
                .with_currency(currency);

        let title = match &parsed.name {
            Some(n) => format!("{n} ({symbol})"),
            None => symbol.clone(),
        };
        let last_close = bars[bars.len() - 1].close;
        let macd_line_str = match macd.points.last().map(|p| (&p.date, &p.outcome)) {
            Some((date, SeriesValueStatus::Available { value })) => format!(
                "macd={:.4}, signal={:.4}, histogram={:.4} as of {date} ({currency})",
                value.macd_line, value.signal_line, value.histogram
            ),
            Some((_, SeriesValueStatus::InsufficientData { required, actual })) => {
                format!("insufficient_data (required {required}, actual {actual})")
            }
            Some((_, SeriesValueStatus::Unavailable { reason })) => {
                format!("unavailable ({reason})")
            }
            None => "insufficient_data (0 bars)".to_owned(),
        };
        let bb_line_str = match bollinger.points.last().map(|p| (&p.date, &p.outcome)) {
            Some((date, SeriesValueStatus::Available { value })) => format!(
                "middle={:.precision$}, upper={:.precision$}, lower={:.precision$} as of {date} ({currency})",
                value.middle, value.upper, value.lower
            ),
            Some((_, SeriesValueStatus::InsufficientData { required, actual })) => {
                format!("insufficient_data (required {required}, actual {actual})")
            }
            Some((_, SeriesValueStatus::Unavailable { reason })) => {
                format!("unavailable ({reason})")
            }
            None => "insufficient_data (0 bars)".to_owned(),
        };

        let lines = vec![
            format!(
                "Quant metrics for {title} | range {range} | window {window_start} to {window_end} | {} daily bars | omitted incomplete: {} | currency {currency}",
                bars.len(),
                parsed.omitted_incomplete_sessions
            ),
            format!(
                "Latest close: {last_close:.precision$} {currency} ({window_end}) | Retrieved {} | risk_free_annual_rate={risk_free_annual_rate:.4} | periods_per_year={TRADING_DAYS_PER_YEAR}",
                fetched.to_rfc3339_opts(SecondsFormat::Secs, true)
            ),
            "Technical indicators:".to_owned(),
            format_scalar_indicator_line("SMA(20)", &sma_20, precision),
            format_scalar_indicator_line("SMA(50)", &sma_50, precision),
            format_scalar_indicator_line("EMA(12)", &ema_12, precision),
            format_scalar_indicator_line("EMA(26)", &ema_26, precision),
            format_scalar_indicator_line("Wilder RSI(14)", &rsi_14, 2),
            format!(
                "- MACD({DEFAULT_MACD_FAST},{DEFAULT_MACD_SLOW},{DEFAULT_MACD_SIGNAL}) [{}]: {macd_line_str}",
                macd.formula_id
            ),
            format!(
                "- Bollinger Bands({DEFAULT_BOLLINGER_PERIOD},{DEFAULT_BOLLINGER_STD_DEV:.1}) [{}]: {bb_line_str}",
                bollinger.formula_id
            ),
            format_scalar_indicator_line("ATR(14)", &atr_14, precision),
            "Risk statistics:".to_owned(),
            format_risk_scalar_line("Annualized Volatility", &vol, true),
            format_max_drawdown_line(&mdd),
            format_risk_scalar_line("Sharpe Ratio", &sharpe, false),
            format_risk_scalar_line("Sortino Ratio", &sortino, false),
            format!("Disclaimer: {PRICE_RETURN_DISCLAIMER}"),
        ];
        Ok(lines.join("\n"))
    })();

    match compute_res {
        Ok(content) => {
            let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            LiveToolExecutionOutcome {
                tool_id: LIVE_TOOL_QUANT_METRICS.to_owned(),
                ok: true,
                status_code: "ok".to_owned(),
                source_name: format!("Yahoo Finance + TerminalQ Quant ({symbol})"),
                source_locator: final_url,
                summary: format!(
                    "Computed quant metrics for {symbol} ({window_start} to {window_end}, {} bars, {currency}).",
                    bars.len()
                ),
                content,
                elapsed_ms,
            }
        }
        Err(err) => failed_outcome(
            LIVE_TOOL_QUANT_METRICS,
            "quant_computation_error",
            "TerminalQ Quant",
            &final_url,
            format!("Quant metrics calculation rejected: {err}"),
            started,
        ),
    }
}

fn format_correlation_matrix_lines(corr: &RiskMetricResult<CorrelationMatrix>) -> Vec<String> {
    let mut lines = vec![format!("Correlation matrix [{}]:", corr.formula_id)];
    match &corr.outcome {
        SeriesValueStatus::Available { value } => {
            lines.push(format!("  {}", value.labels.join(" | ")));
            for (i, row_label) in value.labels.iter().enumerate() {
                let cells: Vec<String> = value.matrix[i]
                    .iter()
                    .map(|cell| match cell {
                        SeriesValueStatus::Available { value } => format!("{value:.4}"),
                        SeriesValueStatus::InsufficientData { .. } => {
                            "insufficient_data".to_owned()
                        }
                        SeriesValueStatus::Unavailable { .. } => "unavailable".to_owned(),
                    })
                    .collect();
                lines.push(format!("  {row_label}: {}", cells.join(" | ")));
            }
        }
        SeriesValueStatus::InsufficientData { required, actual } => {
            lines.push(format!(
                "  insufficient_data (required {required}, actual {actual})"
            ));
        }
        SeriesValueStatus::Unavailable { reason } => {
            lines.push(format!("  unavailable ({reason})"));
        }
    }
    lines
}

async fn execute_compare_tickers(
    args: &Value,
    policy: &BotEgressPolicy,
    started: Instant,
) -> LiveToolExecutionOutcome {
    execute_compare_tickers_with_base(args, policy, YAHOO_FINANCE_BASE_URL, false, started).await
}

async fn execute_compare_tickers_with_base(
    args: &Value,
    policy: &BotEgressPolicy,
    base_url: &str,
    allow_loopback: bool,
    started: Instant,
) -> LiveToolExecutionOutcome {
    let symbols = match parse_compare_symbols(args) {
        Ok(v) => v,
        Err(msg) => {
            return failed_outcome(
                LIVE_TOOL_COMPARE_TICKERS,
                "invalid_symbols",
                "TerminalQ Compare",
                base_url,
                msg,
                started,
            );
        }
    };
    let range = match parse_quant_range(args) {
        Ok(r) => r,
        Err(msg) => {
            return failed_outcome(
                LIVE_TOOL_COMPARE_TICKERS,
                "invalid_range",
                "TerminalQ Compare",
                base_url,
                msg,
                started,
            );
        }
    };
    let risk_free_annual_rate = match parse_risk_free_annual_rate(args) {
        Ok(r) => r,
        Err(msg) => {
            return failed_outcome(
                LIVE_TOOL_COMPARE_TICKERS,
                "invalid_risk_free_rate",
                "TerminalQ Compare",
                base_url,
                msg,
                started,
            );
        }
    };
    let benchmark_symbol = match parse_benchmark_symbol(args, &symbols) {
        Ok(b) => b,
        Err(msg) => {
            return failed_outcome(
                LIVE_TOOL_COMPARE_TICKERS,
                "invalid_benchmark_symbol",
                "TerminalQ Compare",
                base_url,
                msg,
                started,
            );
        }
    };

    let mut inputs = Vec::with_capacity(symbols.len());
    let mut source_urls = Vec::with_capacity(symbols.len());
    let mut symbol_meta = Vec::with_capacity(symbols.len());
    let mut latest_fetched: Option<DateTime<Utc>> = None;
    for symbol in &symbols {
        let url = market_chart_url_with_base(base_url, symbol, range);
        let (final_url, body) =
            match fetch_market_chart_with_policy(&url, policy, allow_loopback).await {
                Ok(v) => v,
                Err(denial) => {
                    return failed_outcome(
                        LIVE_TOOL_COMPARE_TICKERS,
                        denial.code,
                        "Yahoo Finance",
                        &url,
                        denial.message,
                        started,
                    );
                }
            };
        let symbol_fetched = DateTime::<Utc>::from(SystemTime::now());
        latest_fetched =
            Some(latest_fetched.map_or(symbol_fetched, |prev| prev.max(symbol_fetched)));
        let parsed = match parse_yahoo_ohlcv_bars(symbol, range, &body, symbol_fetched) {
            Ok(p) => p,
            Err(msg) => {
                return failed_outcome(
                    LIVE_TOOL_COMPARE_TICKERS,
                    "history_unavailable",
                    "Yahoo Finance",
                    &final_url,
                    msg,
                    started,
                );
            }
        };
        let closes = match parsed
            .bars
            .iter()
            .map(|b| ClosePoint::new(&b.date, b.close))
            .collect::<Result<Vec<_>, _>>()
        {
            Ok(c) => c,
            Err(err) => {
                return failed_outcome(
                    LIVE_TOOL_COMPARE_TICKERS,
                    "history_unavailable",
                    "TerminalQ Compare",
                    &final_url,
                    format!("Invalid close point for {symbol}: {err}"),
                    started,
                );
            }
        };
        source_urls.push(final_url);
        symbol_meta.push((parsed.precision, parsed.omitted_incomplete_sessions));
        inputs.push(CompareSymbolInput::new(
            symbol.clone(),
            parsed.name,
            parsed.currency,
            closes,
        ));
    }
    let fetched = latest_fetched.unwrap_or_else(|| DateTime::<Utc>::from(SystemTime::now()));

    let comparison = match compare_normalized_base_100(
        &inputs,
        risk_free_annual_rate,
        TRADING_DAYS_PER_YEAR,
        benchmark_symbol.as_deref(),
    ) {
        Ok(c) => c,
        Err(err) => {
            return failed_outcome(
                LIVE_TOOL_COMPARE_TICKERS,
                "compare_error",
                "TerminalQ Compare",
                source_urls.first().map(String::as_str).unwrap_or(base_url),
                format!("Comparison rejected: {err}"),
                started,
            );
        }
    };

    let window_label = match (&comparison.window_start, &comparison.window_end) {
        (Some(start), Some(end)) => format!("{start} to {end}"),
        _ => "no overlapping sessions".to_owned(),
    };
    let status_label = match &comparison.status {
        SeriesSummaryStatus::Available {
            available_points, ..
        } => format!("available ({available_points} aligned sessions)"),
        SeriesSummaryStatus::InsufficientData { required, actual } => {
            format!("insufficient_data (required {required}, actual {actual})")
        }
        SeriesSummaryStatus::Unavailable { reason } => format!("unavailable ({reason})"),
    };
    let bench_note = comparison
        .benchmark_symbol
        .as_deref()
        .map(|b| format!(" | benchmark {b}"))
        .unwrap_or_default();

    let mut lines = vec![
        format!(
            "Ticker comparison [{}] | symbols {} | range {range} | base_index={:.1} | currency {} | window {window_label}",
            comparison.formula_id,
            symbols.join(", "),
            comparison.base_index,
            comparison.currency
        ),
        format!(
            "Status: {status_label} | union_sessions={} | aligned_sessions={} | omitted_sessions_count={} | risk_free_annual_rate={risk_free_annual_rate:.4} | periods_per_year={TRADING_DAYS_PER_YEAR}{bench_note}",
            comparison.union_sessions,
            comparison.aligned_sessions,
            comparison.omitted_sessions_count
        ),
        format!(
            "Retrieved {} | Sources: {}",
            fetched.to_rfc3339_opts(SecondsFormat::Secs, true),
            source_urls.join(", ")
        ),
    ];

    for (idx, item) in comparison.series.iter().enumerate() {
        let (precision, omitted_incomplete) = symbol_meta.get(idx).copied().unwrap_or((2, 0));
        let end_index = item
            .points
            .last()
            .map(|p| format!("{:.2}", p.index))
            .unwrap_or_else(|| "unavailable".to_owned());
        let price_range = match (item.start_close, item.end_close) {
            (Some(s), Some(e)) => format!("{s:.precision$} -> {e:.precision$} {}", item.currency),
            _ => "unavailable".to_owned(),
        };
        let incomplete_note = if omitted_incomplete > 0 {
            format!(" | incomplete_dropped={omitted_incomplete}")
        } else {
            String::new()
        };
        lines.push(format!(
            "Series {} | original={} aligned={} omitted={}{incomplete_note} | close {price_range} | index_end={end_index} | return={}",
            item.symbol,
            item.original_sessions_count,
            item.aligned_sessions_count,
            item.omitted_sessions_count,
            item.return_display
        ));
        lines.push(format!(
            "  {}",
            format_risk_scalar_line(
                "Annualized Volatility",
                &item.risk.annualized_volatility,
                true
            )
        ));
        lines.push(format!(
            "  {}",
            format_max_drawdown_line(&item.risk.max_drawdown)
        ));
        lines.push(format!(
            "  {}",
            format_risk_scalar_line("Sharpe Ratio", &item.risk.sharpe_ratio, false)
        ));
        lines.push(format!(
            "  {}",
            format_risk_scalar_line("Sortino Ratio", &item.risk.sortino_ratio, false)
        ));
        if let Some(beta) = &item.risk.beta {
            lines.push(format!(
                "  {}",
                format_risk_scalar_line("Beta", beta, false)
            ));
        }
    }

    lines.extend(format_correlation_matrix_lines(
        &comparison.correlation_matrix,
    ));
    lines.push(format!("Disclaimer: {}", comparison.disclaimer));

    let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    LiveToolExecutionOutcome {
        tool_id: LIVE_TOOL_COMPARE_TICKERS.to_owned(),
        ok: true,
        status_code: "ok".to_owned(),
        source_name: format!("Yahoo Finance + TerminalQ Compare ({})", symbols.join(", ")),
        source_locator: source_urls
            .first()
            .cloned()
            .unwrap_or_else(|| base_url.to_owned()),
        summary: format!(
            "Compared {} across {} aligned sessions ({} omitted; {window_label}, {}).",
            symbols.join(", "),
            comparison.aligned_sessions,
            comparison.omitted_sessions_count,
            comparison.currency
        ),
        content: lines.join("\n"),
        elapsed_ms,
    }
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

fn resolve_sec_user_agent_from_raw(
    raw: Option<&str>,
    tool_id: &str,
    started: Instant,
) -> Result<SecUserAgent, Box<LiveToolExecutionOutcome>> {
    let Some(raw_val) = raw else {
        return Err(Box::new(failed_outcome(
            tool_id,
            "sec_user_agent_missing",
            "SEC EDGAR",
            SEC_WWW_BASE_URL,
            format!(
                "{SEC_USER_AGENT_ENV_VAR} is not set. Configure an operator identity \
                 (e.g. \"AppName/1.0 contact@your-domain.org\") before calling live SEC tools."
            ),
            started,
        )));
    };
    SecUserAgent::parse(raw_val).map_err(|err| {
        let code = if raw_val.trim().is_empty() {
            "sec_user_agent_missing"
        } else {
            "sec_user_agent_invalid"
        };
        Box::new(failed_outcome(
            tool_id,
            code,
            "SEC EDGAR",
            SEC_WWW_BASE_URL,
            format!(
                "{SEC_USER_AGENT_ENV_VAR} rejected: {err}. Configure a real application name \
                 and contact email or https:// URL without placeholder domains."
            ),
            started,
        ))
    })
}

fn resolve_sec_user_agent(
    tool_id: &str,
    started: Instant,
) -> Result<SecUserAgent, Box<LiveToolExecutionOutcome>> {
    let raw = std::env::var(SEC_USER_AGENT_ENV_VAR).ok();
    resolve_sec_user_agent_from_raw(raw.as_deref(), tool_id, started)
}

/// Hardened, rate-limited SEC GET helper that:
/// - enforces `BotEgressPolicy` on every hop
/// - enforces `is_sec_gov_host` on every hop when `!allow_loopback` so `SecUserAgent` never leaks
/// - shares the process-wide `*.sec.gov` GCRA rate limiter and circuit breaker
/// - fails closed when payload exceeds `max_bytes` or contains invalid UTF-8
async fn hardened_sec_get(
    raw_url: &str,
    policy: &BotEgressPolicy,
    accept: &str,
    sec_ua: &SecUserAgent,
    max_bytes: usize,
    allow_loopback: bool,
) -> Result<(String, String), EgressDenial> {
    let limiter = sec_rate_limiter();
    let mut current_url = raw_url.to_owned();

    for _hop in 0..=MAX_VALIDATED_REDIRECTS {
        let target = evaluate_url_against_policy(&current_url, policy, allow_loopback)?;
        if !allow_loopback && !is_sec_gov_host(&target.host) {
            return Err(EgressDenial::new(
                "sec_host_disallowed",
                format!(
                    "Refusing to send SEC identity header to non-sec.gov host '{}'.",
                    target.host
                ),
            ));
        }

        let deadline = TokioInstant::now() + DEFAULT_EGRESS_TOTAL_TIMEOUT;
        limiter.acquire(&target.host, deadline).await.map_err(|e| {
            EgressDenial::new(
                "sec_rate_limited",
                format!("SEC request slot unavailable for {}: {e}", target.host),
            )
        })?;

        let client = build_hardened_client_for_target(
            &target,
            DEFAULT_EGRESS_TOTAL_TIMEOUT,
            Some(sec_ua.as_str()),
        )
        .await;
        let client = match client {
            Ok(c) => c,
            Err(denial) => {
                limiter.cancel_half_open_probe(&target.host);
                return Err(denial);
            }
        };

        let resp = match client
            .get(target.url.clone())
            .header("Accept", accept)
            .send()
            .await
        {
            Ok(r) => r,
            Err(_) => {
                limiter.record_failure(&target.host, None, None, TokioInstant::now());
                return Err(EgressDenial::new(
                    "http_transport_error",
                    format!("Request to {} failed or timed out.", target.host),
                ));
            }
        };

        let status = resp.status();
        let status_code = status.as_u16();
        if status.is_redirection() {
            limiter.record_success(&target.host);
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

        if status_code == 429 || status.is_server_error() {
            let now_utc = DateTime::<Utc>::from(SystemTime::now());
            let retry_after = resp
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|raw| parse_retry_after(raw, now_utc));
            limiter.record_failure(
                &target.host,
                Some(status_code),
                retry_after,
                TokioInstant::now(),
            );
            return Err(EgressDenial::new(
                if status_code == 429 {
                    "sec_rate_limited"
                } else {
                    "http_status_error"
                },
                format!("{} returned HTTP {status_code}.", target.host),
            ));
        }

        if !status.is_success() {
            limiter.record_success(&target.host);
            return Err(EgressDenial::new(
                "http_status_error",
                format!("{} returned HTTP {status_code}.", target.host),
            ));
        }

        let mut resp = resp;
        let mut buf = Vec::new();
        while let Some(chunk) = match resp.chunk().await {
            Ok(c) => c,
            Err(_) => {
                limiter.record_failure(&target.host, None, None, TokioInstant::now());
                return Err(EgressDenial::new(
                    "http_read_error",
                    "Failed reading upstream SEC response body.",
                ));
            }
        } {
            if buf.len().saturating_add(chunk.len()) > max_bytes {
                limiter.record_success(&target.host);
                return Err(EgressDenial::new(
                    "response_too_large",
                    format!(
                        "SEC response from {} exceeded maximum allowed {max_bytes} bytes.",
                        target.host
                    ),
                ));
            }
            buf.extend_from_slice(&chunk);
        }

        limiter.record_success(&target.host);
        let text = String::from_utf8(buf).map_err(|_| {
            EgressDenial::new(
                "invalid_utf8",
                format!("SEC response from {} was not valid UTF-8.", target.host),
            )
        })?;
        return Ok((target.url.to_string(), text));
    }

    Err(EgressDenial::new(
        "too_many_redirects",
        "Exceeded maximum validated redirect hops.",
    ))
}

enum SecCompanyTarget {
    Cik(u64),
    Ticker(String),
}

fn parse_sec_company_target(
    args: &Value,
    tool_id: &str,
    started: Instant,
) -> Result<SecCompanyTarget, Box<LiveToolExecutionOutcome>> {
    if let Some(raw_cik) = args.get("cik").and_then(Value::as_str) {
        let trimmed = raw_cik.trim();
        if !trimmed.is_empty() && trimmed.len() <= 10 && trimmed.bytes().all(|b| b.is_ascii_digit())
        {
            if let Ok(cik) = trimmed.parse::<u64>() {
                if cik > 0 {
                    return Ok(SecCompanyTarget::Cik(cik));
                }
            }
        }
        return Err(Box::new(failed_outcome(
            tool_id,
            "invalid_cik",
            "SEC EDGAR",
            SEC_WWW_BASE_URL,
            format!("{tool_id} received an invalid CIK; supply 1-10 ASCII digits."),
            started,
        )));
    }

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
        return Err(Box::new(failed_outcome(
            tool_id,
            "invalid_ticker",
            "SEC EDGAR",
            SEC_WWW_BASE_URL,
            format!(
                "{tool_id} requires a valid US stock ticker (e.g. AAPL, MSFT) or 10-digit cik."
            ),
            started,
        )));
    }
    Ok(SecCompanyTarget::Ticker(ticker))
}

#[allow(clippy::too_many_arguments)]
async fn resolve_sec_cik(
    target: &SecCompanyTarget,
    www_base: &str,
    policy: &BotEgressPolicy,
    sec_ua: &SecUserAgent,
    allow_loopback: bool,
    tool_id: &str,
    started: Instant,
) -> Result<(u64, String, String), Box<LiveToolExecutionOutcome>> {
    match target {
        SecCompanyTarget::Cik(cik) => Ok((*cik, format!("CIK {cik:010}"), format!("CIK{cik:010}"))),
        SecCompanyTarget::Ticker(ticker) => {
            let tickers_url = format!("{www_base}/files/company_tickers.json");
            let (_u, tickers_body) = hardened_sec_get(
                &tickers_url,
                policy,
                "application/json",
                sec_ua,
                MAX_SEC_METADATA_BYTES,
                allow_loopback,
            )
            .await
            .map_err(|denial| {
                Box::new(failed_outcome(
                    tool_id,
                    denial.code,
                    "SEC EDGAR",
                    &tickers_url,
                    denial.message,
                    started,
                ))
            })?;

            let Ok(tickers_json) = serde_json::from_str::<Value>(&tickers_body) else {
                return Err(Box::new(failed_outcome(
                    tool_id,
                    "parse_error",
                    "SEC EDGAR",
                    &tickers_url,
                    "Could not parse SEC company_tickers.json.".to_owned(),
                    started,
                )));
            };

            if let Some(map) = tickers_json.as_object() {
                for entry in map.values() {
                    if entry
                        .get("ticker")
                        .and_then(Value::as_str)
                        .is_some_and(|t| t.eq_ignore_ascii_case(ticker))
                    {
                        if let Some(cik) = entry.get("cik_str").and_then(Value::as_u64) {
                            let title = entry
                                .get("title")
                                .and_then(Value::as_str)
                                .unwrap_or(ticker)
                                .to_owned();
                            return Ok((cik, title, ticker.clone()));
                        }
                    }
                }
            }
            Err(Box::new(failed_outcome(
                tool_id,
                "ticker_not_found",
                "SEC EDGAR",
                &tickers_url,
                format!("Ticker '{ticker}' was not found in SEC EDGAR company_tickers.json."),
                started,
            )))
        }
    }
}

/// Validates a single SEC archive document filename, optionally stripping a single
/// leading XSLT viewer directory prefix (such as `xslF345X05/form4.xml`).
fn sanitize_sec_archive_filename(raw: &str, required_ext: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.contains('\\')
        || trimmed.contains('?')
        || trimmed.contains('#')
        || trimmed.contains("..")
    {
        return None;
    }
    let filename = match trimmed.split_once('/') {
        Some((prefix, rest)) => {
            if !prefix.to_ascii_lowercase().starts_with("xsl") || rest.contains('/') {
                return None;
            }
            rest
        }
        None => trimmed,
    };
    if filename.is_empty()
        || filename.len() > 160
        || filename.starts_with('.')
        || !filename
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    {
        return None;
    }
    let lower = filename.to_ascii_lowercase();
    let ext_ok = match required_ext {
        "xml" => lower.ends_with(".xml"),
        "htm" => lower.ends_with(".htm") || lower.ends_with(".html"),
        _ => false,
    };
    if ext_ok {
        Some(filename.to_owned())
    } else {
        None
    }
}

fn validate_accession_nodashes(accession: &str) -> Option<String> {
    let trimmed = accession.trim();
    let parts: Vec<&str> = trimmed.split('-').collect();
    if parts.len() != 3
        || parts[0].len() != 10
        || parts[1].len() != 2
        || parts[2].len() != 6
        || !parts.iter().all(|p| p.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    Some(parts.concat())
}

async fn execute_sec_edgar(
    args: &Value,
    policy: &BotEgressPolicy,
    started: Instant,
) -> LiveToolExecutionOutcome {
    let sec_ua = match resolve_sec_user_agent(LIVE_TOOL_SEC_EDGAR, started) {
        Ok(ua) => ua,
        Err(outcome) => return *outcome,
    };
    execute_sec_edgar_with_bases(
        args,
        policy,
        &sec_ua,
        SEC_WWW_BASE_URL,
        SEC_DATA_BASE_URL,
        false,
        started,
    )
    .await
}

async fn execute_sec_edgar_with_bases(
    args: &Value,
    policy: &BotEgressPolicy,
    sec_ua: &SecUserAgent,
    www_base: &str,
    data_base: &str,
    allow_loopback: bool,
    started: Instant,
) -> LiveToolExecutionOutcome {
    let target = match parse_sec_company_target(args, LIVE_TOOL_SEC_EDGAR, started) {
        Ok(t) => t,
        Err(outcome) => return *outcome,
    };
    let (cik, company_title, label) = match resolve_sec_cik(
        &target,
        www_base,
        policy,
        sec_ua,
        allow_loopback,
        LIVE_TOOL_SEC_EDGAR,
        started,
    )
    .await
    {
        Ok(v) => v,
        Err(outcome) => return *outcome,
    };

    let sub_url = format!("{data_base}/submissions/CIK{cik:010}.json");
    match hardened_sec_get(
        &sub_url,
        policy,
        "application/json",
        sec_ua,
        MAX_SEC_METADATA_BYTES,
        allow_loopback,
    )
    .await
    {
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
                "SEC EDGAR recent filings for {company_title} ({label}, CIK {cik:010}):"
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
                source_name: format!("SEC EDGAR ({label})"),
                source_locator: final_url,
                summary: format!("Retrieved recent SEC filings for {company_title} ({label})."),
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

async fn execute_sec_financials(
    args: &Value,
    policy: &BotEgressPolicy,
    started: Instant,
) -> LiveToolExecutionOutcome {
    let sec_ua = match resolve_sec_user_agent(LIVE_TOOL_SEC_FINANCIALS, started) {
        Ok(ua) => ua,
        Err(outcome) => return *outcome,
    };
    execute_sec_financials_with_bases(
        args,
        policy,
        &sec_ua,
        SEC_WWW_BASE_URL,
        SEC_DATA_BASE_URL,
        false,
        started,
    )
    .await
}

async fn execute_sec_financials_with_bases(
    args: &Value,
    policy: &BotEgressPolicy,
    sec_ua: &SecUserAgent,
    www_base: &str,
    data_base: &str,
    allow_loopback: bool,
    started: Instant,
) -> LiveToolExecutionOutcome {
    let target = match parse_sec_company_target(args, LIVE_TOOL_SEC_FINANCIALS, started) {
        Ok(t) => t,
        Err(outcome) => return *outcome,
    };
    let (cik, company_title, label) = match resolve_sec_cik(
        &target,
        www_base,
        policy,
        sec_ua,
        allow_loopback,
        LIVE_TOOL_SEC_FINANCIALS,
        started,
    )
    .await
    {
        Ok(v) => v,
        Err(outcome) => return *outcome,
    };

    let url = format!("{data_base}/api/xbrl/companyfacts/CIK{cik:010}.json");
    let (final_url, body) = match hardened_sec_get(
        &url,
        policy,
        "application/json",
        sec_ua,
        DEFAULT_MAX_COMPANYFACTS_BYTES,
        allow_loopback,
    )
    .await
    {
        Ok(v) => v,
        Err(denial) => {
            return failed_outcome(
                LIVE_TOOL_SEC_FINANCIALS,
                denial.code,
                "SEC EDGAR XBRL",
                &url,
                denial.message,
                started,
            );
        }
    };

    let facts = match normalize_companyfacts_json(&body) {
        Ok(f) => f,
        Err(err) => {
            return failed_outcome(
                LIVE_TOOL_SEC_FINANCIALS,
                "xbrl_parse_error",
                "SEC EDGAR XBRL",
                &final_url,
                format!("Could not normalize SEC XBRL companyfacts: {err}"),
                started,
            );
        }
    };

    let content = format_normalized_companyfacts(&label, &company_title, &facts);
    let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    LiveToolExecutionOutcome {
        tool_id: LIVE_TOOL_SEC_FINANCIALS.to_owned(),
        ok: true,
        status_code: "ok".to_owned(),
        source_name: format!("SEC EDGAR XBRL ({label})"),
        source_locator: final_url,
        summary: format!(
            "Normalized SEC XBRL companyfacts for {} (CIK {}): {} annual, {} quarterly{}.",
            facts.entity_name,
            facts.cik,
            facts.annual.len(),
            facts.quarterly.len(),
            if facts.ttm.is_some() { ", TTM" } else { "" }
        ),
        content,
        elapsed_ms,
    }
}

fn format_xbrl_metric(label: &str, metric: &XbrlMetricValue) -> String {
    match metric {
        XbrlMetricValue::Available {
            value,
            unit,
            citations,
            ..
        } => {
            let cite = if citations.is_empty() {
                String::new()
            } else {
                let parts: Vec<String> = citations
                    .iter()
                    .map(|c| {
                        let restated = if c.restated { " [restated]" } else { "" };
                        format!(
                            "{}:{} accn {}{restated}",
                            c.taxonomy, c.tag, c.accession_number
                        )
                    })
                    .collect();
                format!(" ({})", parts.join("; "))
            };
            format!("  - {label}: {value:.2} {unit}{cite}")
        }
        XbrlMetricValue::Unavailable { reason } => {
            format!("  - {label}: unavailable ({reason})")
        }
    }
}

fn format_xbrl_period(heading: &str, p: &NormalizedFinancialPeriod) -> Vec<String> {
    let fp = p.fiscal_period.as_deref().unwrap_or("-");
    let fy = p
        .fiscal_year
        .map(|y| y.to_string())
        .unwrap_or_else(|| "-".to_owned());
    let mut lines = vec![format!("{heading} | FY{fy} {fp} | end {}", p.period_end)];
    lines.push(format_xbrl_metric("Revenue", &p.income_statement.revenue));
    lines.push(format_xbrl_metric(
        "Gross Margin %",
        &p.derived.gross_margin_pct,
    ));
    lines.push(format_xbrl_metric(
        "Operating Income",
        &p.income_statement.operating_income,
    ));
    lines.push(format_xbrl_metric(
        "Operating Margin %",
        &p.derived.operating_margin_pct,
    ));
    lines.push(format_xbrl_metric(
        "Net Income",
        &p.income_statement.net_income,
    ));
    lines.push(format_xbrl_metric(
        "Net Margin %",
        &p.derived.net_margin_pct,
    ));
    lines.push(format_xbrl_metric(
        "Diluted EPS",
        &p.income_statement.eps_diluted,
    ));
    lines.push(format_xbrl_metric(
        "Free Cash Flow",
        &p.cash_flow.free_cash_flow,
    ));
    lines.push(format_xbrl_metric(
        "Cash & ST Investments",
        &p.balance_sheet.total_cash_and_short_term_investments,
    ));
    lines.push(format_xbrl_metric(
        "Total Debt",
        &p.balance_sheet.total_debt,
    ));
    lines.push(format_xbrl_metric(
        "Diluted Shares",
        &p.balance_sheet.diluted_shares,
    ));
    lines
}

fn format_normalized_companyfacts(
    label: &str,
    company_title: &str,
    facts: &NormalizedCompanyFacts,
) -> String {
    let mut lines = vec![format!(
        "SEC EDGAR XBRL companyfacts for {} ({label}, CIK {}, source: {}):",
        facts.entity_name, facts.cik, company_title
    )];
    if let Some(ref ttm) = facts.ttm {
        lines.extend(format_xbrl_period("TTM", ttm));
    }
    for annual in facts.annual.iter().take(3) {
        lines.extend(format_xbrl_period("Annual", annual));
    }
    for qtr in facts.quarterly.iter().take(4) {
        lines.extend(format_xbrl_period("Quarterly", qtr));
    }
    lines.join("\n")
}

async fn execute_sec_insiders(
    args: &Value,
    policy: &BotEgressPolicy,
    started: Instant,
) -> LiveToolExecutionOutcome {
    let sec_ua = match resolve_sec_user_agent(LIVE_TOOL_SEC_INSIDERS, started) {
        Ok(ua) => ua,
        Err(outcome) => return *outcome,
    };
    execute_sec_insiders_with_bases(
        args,
        policy,
        &sec_ua,
        SEC_WWW_BASE_URL,
        SEC_DATA_BASE_URL,
        false,
        started,
    )
    .await
}

async fn execute_sec_insiders_with_bases(
    args: &Value,
    policy: &BotEgressPolicy,
    sec_ua: &SecUserAgent,
    www_base: &str,
    data_base: &str,
    allow_loopback: bool,
    started: Instant,
) -> LiveToolExecutionOutcome {
    let target = match parse_sec_company_target(args, LIVE_TOOL_SEC_INSIDERS, started) {
        Ok(t) => t,
        Err(outcome) => return *outcome,
    };
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .and_then(|v| usize::try_from(v).ok())
        .map(|v| v.clamp(1, MAX_INSIDER_LIMIT))
        .unwrap_or(DEFAULT_INSIDER_LIMIT);

    let (cik, company_title, label) = match resolve_sec_cik(
        &target,
        www_base,
        policy,
        sec_ua,
        allow_loopback,
        LIVE_TOOL_SEC_INSIDERS,
        started,
    )
    .await
    {
        Ok(v) => v,
        Err(outcome) => return *outcome,
    };

    let sub_url = format!("{data_base}/submissions/CIK{cik:010}.json");
    let (final_sub_url, sub_body) = match hardened_sec_get(
        &sub_url,
        policy,
        "application/json",
        sec_ua,
        MAX_SEC_METADATA_BYTES,
        allow_loopback,
    )
    .await
    {
        Ok(v) => v,
        Err(denial) => {
            return failed_outcome(
                LIVE_TOOL_SEC_INSIDERS,
                denial.code,
                "SEC Form 4",
                &sub_url,
                denial.message,
                started,
            );
        }
    };

    let Ok(sub_json) = serde_json::from_str::<Value>(&sub_body) else {
        return failed_outcome(
            LIVE_TOOL_SEC_INSIDERS,
            "parse_error",
            "SEC Form 4",
            &final_sub_url,
            "Could not parse SEC submissions JSON.".to_owned(),
            started,
        );
    };

    let (Some(forms), Some(dates), Some(accessions), Some(docs)) = (
        sub_json
            .pointer("/filings/recent/form")
            .and_then(Value::as_array),
        sub_json
            .pointer("/filings/recent/filingDate")
            .and_then(Value::as_array),
        sub_json
            .pointer("/filings/recent/accessionNumber")
            .and_then(Value::as_array),
        sub_json
            .pointer("/filings/recent/primaryDocument")
            .and_then(Value::as_array),
    ) else {
        return failed_outcome(
            LIVE_TOOL_SEC_INSIDERS,
            "parse_error",
            "SEC Form 4",
            &final_sub_url,
            "SEC submissions JSON missing recent filings arrays.".to_owned(),
            started,
        );
    };

    let mut lines = vec![format!(
        "SEC Form 4 insider filings for {company_title} ({label}, CIK {cik:010}):"
    )];
    let mut fetched = 0usize;
    let mut attempted = 0usize;
    let mut last_failure_code: Option<&'static str> = None;
    let mut first_doc_url: Option<String> = None;

    for (idx, form_val) in forms.iter().enumerate() {
        if attempted >= limit {
            break;
        }
        let form = form_val.as_str().unwrap_or("");
        if !matches!(form, "4" | "4/A") {
            continue;
        }
        let filing_date = dates.get(idx).and_then(Value::as_str).unwrap_or("unknown");
        let accn = accessions.get(idx).and_then(Value::as_str).unwrap_or("");
        let primary_doc = docs.get(idx).and_then(Value::as_str).unwrap_or("");
        let Some(accn_nodashes) = validate_accession_nodashes(accn) else {
            continue;
        };
        let Some(filename) = sanitize_sec_archive_filename(primary_doc, "xml") else {
            continue;
        };
        attempted += 1;
        let doc_url = format!("{www_base}/Archives/edgar/data/{cik}/{accn_nodashes}/{filename}");
        match hardened_sec_get(
            &doc_url,
            policy,
            "application/xml, text/xml",
            sec_ua,
            MAX_SEC_XML_BYTES,
            allow_loopback,
        )
        .await
        {
            Ok((resolved_url, xml)) => match parse_form4_xml(&xml, accn) {
                Ok(report) => {
                    if first_doc_url.is_none() {
                        first_doc_url = Some(resolved_url);
                    }
                    let owner_names = if report.owners.is_empty() {
                        "unknown owner".to_owned()
                    } else {
                        report
                            .owners
                            .iter()
                            .map(|o| {
                                let role = o.officer_title.as_deref().unwrap_or(if o.is_director {
                                    "Director"
                                } else if o.is_ten_percent_owner {
                                    "10% Owner"
                                } else {
                                    "Insider"
                                });
                                format!("{} ({role})", o.name)
                            })
                            .collect::<Vec<_>>()
                            .join(", ")
                    };
                    lines.push(format!(
                        "- {form} filed {filing_date} | accn {} | {owner_names}",
                        report.accession_number
                    ));
                    for tx in report.transactions.iter().take(6) {
                        let code = tx.transaction_code.as_deref().unwrap_or("?");
                        let ad = tx.acquired_disposed_code.as_deref().unwrap_or("?");
                        let shares = tx
                            .shares
                            .map(|v| format!("{v:.2}"))
                            .unwrap_or_else(|| "n/a".to_owned());
                        let price = tx
                            .price_per_share
                            .map(|v| format!("${v:.2}"))
                            .unwrap_or_else(|| "n/a".to_owned());
                        let deriv = if tx.is_derivative {
                            " [derivative]"
                        } else {
                            ""
                        };
                        let dt = tx.transaction_date.as_deref().unwrap_or(filing_date);
                        lines.push(format!(
                            "    * {dt} | code {code} ({ad}) | {} | shares {shares} @ {price}{deriv}",
                            tx.security_title
                        ));
                    }
                    fetched += 1;
                    if fetched >= limit {
                        break;
                    }
                }
                Err(err) => {
                    last_failure_code = Some("xml_parse_error");
                    lines.push(format!("- {form} {accn}: XML parse rejected ({err})"));
                }
            },
            Err(denial) => {
                last_failure_code = Some(denial.code);
                lines.push(format!(
                    "- {form} {accn}: fetch failed ({}: {})",
                    denial.code, denial.message
                ));
                if matches!(
                    denial.code,
                    "sec_rate_limited"
                        | "domain_not_allowlisted"
                        | "internet_disabled"
                        | "sec_host_disallowed"
                ) {
                    break;
                }
            }
        }
    }

    if fetched == 0 {
        let code = last_failure_code.unwrap_or("form4_not_found");
        return failed_outcome(
            LIVE_TOOL_SEC_INSIDERS,
            code,
            "SEC Form 4",
            &final_sub_url,
            lines.join("\n"),
            started,
        );
    }

    let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    LiveToolExecutionOutcome {
        tool_id: LIVE_TOOL_SEC_INSIDERS.to_owned(),
        ok: true,
        status_code: "ok".to_owned(),
        source_name: format!("SEC Form 4 ({label})"),
        source_locator: first_doc_url.unwrap_or(final_sub_url),
        summary: format!(
            "Parsed {fetched} recent SEC Form 4 filing(s) for {company_title} ({label})."
        ),
        content: lines.join("\n"),
        elapsed_ms,
    }
}

fn parse_narrative_section_arg(raw: &str) -> Option<(SecNarrativeSection, &'static str)> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "8k_item_202" => Some((SecNarrativeSection::Form8KItem202, "8-K")),
        "8k_exhibit_99_1" => Some((SecNarrativeSection::Form8KExhibit991, "8-K")),
        "10k_item_1a" => Some((SecNarrativeSection::Form10KItem1ARiskFactors, "10-K")),
        "10k_item_7" => Some((SecNarrativeSection::Form10KItem7Mdna, "10-K")),
        "10q_item_2" => Some((SecNarrativeSection::Form10QItem2Mdna, "10-Q")),
        "10q_item_1a" => Some((SecNarrativeSection::Form10QItem1ARiskFactors, "10-Q")),
        _ => None,
    }
}

fn is_exhibit_99_1_filename(name: &str) -> bool {
    const PATTERNS: &[&str] = &[
        "ex99-1",
        "ex99_1",
        "ex99.1",
        "ex991",
        "ex-99-1",
        "ex_99_1",
        "exhibit99-1",
        "exhibit99_1",
        "exhibit99.1",
        "exhibit991",
        "99-1",
        "99_1",
        "99.1",
    ];
    let lower = name.to_ascii_lowercase();
    PATTERNS.iter().any(|pat| {
        lower.match_indices(pat).any(|(start, _)| {
            let before = start
                .checked_sub(1)
                .and_then(|i| lower.as_bytes().get(i).copied());
            let after = lower.as_bytes().get(start + pat.len()).copied();
            !before.is_some_and(|b| b.is_ascii_digit())
                && !after.is_some_and(|b| b.is_ascii_digit())
        })
    })
}

async fn execute_sec_filing_section(
    args: &Value,
    policy: &BotEgressPolicy,
    started: Instant,
) -> LiveToolExecutionOutcome {
    let sec_ua = match resolve_sec_user_agent(LIVE_TOOL_SEC_FILING_SECTION, started) {
        Ok(ua) => ua,
        Err(outcome) => return *outcome,
    };
    execute_sec_filing_section_with_bases(
        args,
        policy,
        &sec_ua,
        SEC_WWW_BASE_URL,
        SEC_DATA_BASE_URL,
        false,
        started,
    )
    .await
}

async fn execute_sec_filing_section_with_bases(
    args: &Value,
    policy: &BotEgressPolicy,
    sec_ua: &SecUserAgent,
    www_base: &str,
    data_base: &str,
    allow_loopback: bool,
    started: Instant,
) -> LiveToolExecutionOutcome {
    let target = match parse_sec_company_target(args, LIVE_TOOL_SEC_FILING_SECTION, started) {
        Ok(t) => t,
        Err(outcome) => return *outcome,
    };
    let section_raw = args.get("section").and_then(Value::as_str).unwrap_or("");
    let Some((section, form_type)) = parse_narrative_section_arg(section_raw) else {
        return failed_outcome(
            LIVE_TOOL_SEC_FILING_SECTION,
            "invalid_section",
            "SEC EDGAR Filings",
            SEC_WWW_BASE_URL,
            "sec_filing_section requires section in: 8k_item_202, 8k_exhibit_99_1, 10k_item_1a, 10k_item_7, 10q_item_2, 10q_item_1a.".to_owned(),
            started,
        );
    };
    let max_chars = args
        .get("max_chars")
        .and_then(Value::as_u64)
        .and_then(|v| usize::try_from(v).ok())
        .map(|v| v.clamp(MIN_FILING_SECTION_MAX_CHARS, MAX_FILING_SECTION_MAX_CHARS))
        .unwrap_or(DEFAULT_FILING_SECTION_MAX_CHARS);

    let (cik, company_title, label) = match resolve_sec_cik(
        &target,
        www_base,
        policy,
        sec_ua,
        allow_loopback,
        LIVE_TOOL_SEC_FILING_SECTION,
        started,
    )
    .await
    {
        Ok(v) => v,
        Err(outcome) => return *outcome,
    };

    let sub_url = format!("{data_base}/submissions/CIK{cik:010}.json");
    let (final_sub_url, sub_body) = match hardened_sec_get(
        &sub_url,
        policy,
        "application/json",
        sec_ua,
        MAX_SEC_METADATA_BYTES,
        allow_loopback,
    )
    .await
    {
        Ok(v) => v,
        Err(denial) => {
            return failed_outcome(
                LIVE_TOOL_SEC_FILING_SECTION,
                denial.code,
                "SEC EDGAR Filings",
                &sub_url,
                denial.message,
                started,
            );
        }
    };

    let Ok(sub_json) = serde_json::from_str::<Value>(&sub_body) else {
        return failed_outcome(
            LIVE_TOOL_SEC_FILING_SECTION,
            "parse_error",
            "SEC EDGAR Filings",
            &final_sub_url,
            "Could not parse SEC submissions JSON.".to_owned(),
            started,
        );
    };

    let (Some(forms), Some(dates), Some(accessions), Some(docs)) = (
        sub_json
            .pointer("/filings/recent/form")
            .and_then(Value::as_array),
        sub_json
            .pointer("/filings/recent/filingDate")
            .and_then(Value::as_array),
        sub_json
            .pointer("/filings/recent/accessionNumber")
            .and_then(Value::as_array),
        sub_json
            .pointer("/filings/recent/primaryDocument")
            .and_then(Value::as_array),
    ) else {
        return failed_outcome(
            LIVE_TOOL_SEC_FILING_SECTION,
            "parse_error",
            "SEC EDGAR Filings",
            &final_sub_url,
            "SEC submissions JSON missing recent filings arrays.".to_owned(),
            started,
        );
    };

    let mut matched: Option<(String, String, String, String)> = None;
    for (idx, form_val) in forms.iter().enumerate() {
        let form = form_val.as_str().unwrap_or("");
        if form != form_type {
            continue;
        }
        let filing_date = dates.get(idx).and_then(Value::as_str).unwrap_or("");
        let accn = accessions.get(idx).and_then(Value::as_str).unwrap_or("");
        let primary_doc = docs.get(idx).and_then(Value::as_str).unwrap_or("");
        let Some(accn_nodashes) = validate_accession_nodashes(accn) else {
            continue;
        };
        let Some(filename) = sanitize_sec_archive_filename(primary_doc, "htm") else {
            continue;
        };
        matched = Some((
            accn.to_owned(),
            accn_nodashes,
            filing_date.to_owned(),
            filename,
        ));
        break;
    }

    let Some((accn, accn_nodashes, filing_date, primary_filename)) = matched else {
        return failed_outcome(
            LIVE_TOOL_SEC_FILING_SECTION,
            "filing_not_found",
            "SEC EDGAR Filings",
            &final_sub_url,
            format!("No recent {form_type} filing found for {company_title} ({label})."),
            started,
        );
    };

    let target_filename = if section == SecNarrativeSection::Form8KExhibit991 {
        if is_exhibit_99_1_filename(&primary_filename) {
            primary_filename
        } else {
            let index_url =
                format!("{www_base}/Archives/edgar/data/{cik}/{accn_nodashes}/index.json");
            let (final_index_url, idx_body) = match hardened_sec_get(
                &index_url,
                policy,
                "application/json",
                sec_ua,
                MAX_SEC_INDEX_JSON_BYTES,
                allow_loopback,
            )
            .await
            {
                Ok(v) => v,
                Err(denial) => {
                    return failed_outcome(
                        LIVE_TOOL_SEC_FILING_SECTION,
                        denial.code,
                        "SEC EDGAR Filings",
                        &index_url,
                        denial.message,
                        started,
                    );
                }
            };
            let idx_json = match serde_json::from_str::<Value>(&idx_body) {
                Ok(v) => v,
                Err(_) => {
                    return failed_outcome(
                        LIVE_TOOL_SEC_FILING_SECTION,
                        "parse_error",
                        "SEC EDGAR Filings",
                        &final_index_url,
                        format!("Could not parse SEC index.json for accession {accn}."),
                        started,
                    );
                }
            };
            let found = idx_json
                .pointer("/directory/item")
                .and_then(Value::as_array)
                .and_then(|items| {
                    items.iter().find_map(|item| {
                        let name = item.get("name").and_then(Value::as_str)?;
                        if is_exhibit_99_1_filename(name) {
                            sanitize_sec_archive_filename(name, "htm")
                        } else {
                            None
                        }
                    })
                });
            match found {
                Some(ex_name) => ex_name,
                None => {
                    return failed_outcome(
                        LIVE_TOOL_SEC_FILING_SECTION,
                        "section_not_found",
                        "SEC EDGAR Filings",
                        &final_index_url,
                        format!(
                            "No Exhibit 99.1 HTML document found for {form_type} accession {accn}."
                        ),
                        started,
                    );
                }
            }
        }
    } else {
        primary_filename
    };

    let doc_url = format!("{www_base}/Archives/edgar/data/{cik}/{accn_nodashes}/{target_filename}");
    let (final_doc_url, html) = match hardened_sec_get(
        &doc_url,
        policy,
        "text/html, application/xhtml+xml",
        sec_ua,
        MAX_SEC_HTML_BYTES,
        allow_loopback,
    )
    .await
    {
        Ok(v) => v,
        Err(denial) => {
            return failed_outcome(
                LIVE_TOOL_SEC_FILING_SECTION,
                denial.code,
                "SEC EDGAR Filings",
                &doc_url,
                denial.message,
                started,
            );
        }
    };

    let extracted = match section {
        SecNarrativeSection::Form8KItem202 => {
            extract_8k_item_202(&html, &accn, &filing_date, max_chars)
        }
        SecNarrativeSection::Form8KExhibit991 => {
            extract_exhibit_99_1(&html, &accn, &filing_date, max_chars)
        }
        _ => extract_10k_10q_section(&html, &accn, &filing_date, section, max_chars),
    };

    match extracted {
        Ok(ex) => {
            let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            let truncated_note = if ex.truncated { " [truncated]" } else { "" };
            let content = format!(
                "{} | {} | filed {} | accn {}{truncated_note}\n\n{}",
                company_title, ex.section_label, ex.filing_date, ex.accession_number, ex.excerpt
            );
            LiveToolExecutionOutcome {
                tool_id: LIVE_TOOL_SEC_FILING_SECTION.to_owned(),
                ok: true,
                status_code: "ok".to_owned(),
                source_name: format!("SEC {} ({label})", ex.form),
                source_locator: final_doc_url,
                summary: format!(
                    "Extracted {} ({} chars{truncated_note}) for {company_title} ({label}).",
                    ex.section_label, ex.char_len
                ),
                content,
                elapsed_ms,
            }
        }
        Err(err) => failed_outcome(
            LIVE_TOOL_SEC_FILING_SECTION,
            "section_not_found",
            "SEC EDGAR Filings",
            &final_doc_url,
            format!("Failed to extract {}: {err}", section.label()),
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

    #[tokio::test]
    async fn web_search_searxng_fails_closed_non_loopback_and_returns_sanitized_loopback_results() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let policy = BotEgressPolicy {
            internet_enabled: true,
            mode: crate::bot_egress::EgressMode::Allowlist,
            domains: vec!["sec.gov".to_owned()],
        };
        let rejected = execute_web_search_with_searxng(
            &serde_json::json!({ "query": "treasury curve" }),
            &policy,
            Some("http://example.test:8080"),
            Instant::now(),
        )
        .await;
        assert!(!rejected.ok);
        assert_eq!(rejected.status_code, "searxng_endpoint_invalid");

        let body = r#"{
            "query": "sec filings",
            "results": [
                {"title": "<b>EDGAR</b> Search", "url": "https://www.sec.gov/edgar/search/", "content": "<p>Allowed filing</p>", "engine": "gov"},
                {"title": "Disallowed Domain", "url": "https://home.treasury.gov/rates", "content": "drop"},
                {"title": "Metadata SSRF", "url": "http://169.254.169.254/latest/meta-data/", "content": "drop"},
                {"title": "Drop Me", "url": "javascript:void(0)", "content": "bad"}
            ]
        }"#;
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = sock.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let ok = execute_web_search_with_searxng(
            &serde_json::json!({ "query": "sec filings" }),
            &policy,
            Some(&format!("http://{addr}")),
            Instant::now(),
        )
        .await;
        assert!(ok.ok);
        assert_eq!(ok.status_code, "ok");
        assert!(ok.content.contains("EDGAR Search"));
        assert!(!ok.content.contains("home.treasury.gov"));
        assert!(!ok.content.contains("169.254.169.254"));
        assert!(!ok.content.contains("javascript:"));
        assert!(!ok.content.contains("<b>"));
        server.abort();
    }

    #[tokio::test]
    async fn web_search_searxng_filters_egress_before_applying_result_limit() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let policy = BotEgressPolicy {
            internet_enabled: true,
            mode: crate::bot_egress::EgressMode::Allowlist,
            domains: vec!["sec.gov".to_owned()],
        };
        let mut results = Vec::new();
        for i in 0..9 {
            results.push(serde_json::json!({
                "title": format!("Blocked {i}"),
                "url": format!("https://home.treasury.gov/doc-{i}"),
                "content": "drop"
            }));
        }
        for i in 0..10 {
            results.push(serde_json::json!({
                "title": format!("Allowed {i}"),
                "url": format!("https://www.sec.gov/Archives/doc-{i}"),
                "content": "keep"
            }));
        }
        let body = serde_json::json!({
            "query": "sec filings",
            "results": results,
        })
        .to_string();

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = sock.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let ok = execute_web_search_with_searxng(
            &serde_json::json!({ "query": "sec filings" }),
            &policy,
            Some(&format!("http://{addr}")),
            Instant::now(),
        )
        .await;
        assert!(ok.ok);
        assert_eq!(ok.status_code, "ok");
        assert!(ok.source_name.contains("8 results"));
        assert!(ok.content.contains("Allowed 0"));
        assert!(ok.content.contains("Allowed 7"));
        assert!(!ok.content.contains("Allowed 8"));
        assert!(!ok.content.contains("Blocked 0"));
        server.abort();
    }

    #[test]
    fn sec_user_agent_fails_closed_for_missing_empty_and_placeholder() {
        let missing =
            resolve_sec_user_agent_from_raw(None, LIVE_TOOL_SEC_FINANCIALS, Instant::now())
                .expect_err("missing UA must fail closed");
        assert_eq!(missing.status_code, "sec_user_agent_missing");
        assert!(missing.summary.contains("TERMINALQ_SEC_USER_AGENT"));

        let empty =
            resolve_sec_user_agent_from_raw(Some("   "), LIVE_TOOL_SEC_INSIDERS, Instant::now())
                .expect_err("empty UA must fail closed");
        assert_eq!(empty.status_code, "sec_user_agent_missing");

        let placeholder = resolve_sec_user_agent_from_raw(
            Some("TerminalQ-Research/0.1 (research@example.test)"),
            LIVE_TOOL_SEC_FILING_SECTION,
            Instant::now(),
        )
        .expect_err("placeholder UA must fail closed");
        assert_eq!(placeholder.status_code, "sec_user_agent_invalid");
        assert!(!placeholder.summary.contains("research@example.test"));
    }

    #[test]
    fn sec_archive_filename_sanitizer_strips_xsl_and_blocks_traversal() {
        assert_eq!(
            sanitize_sec_archive_filename("xslF345X05/form4.xml", "xml").as_deref(),
            Some("form4.xml")
        );
        assert_eq!(
            sanitize_sec_archive_filename("acme-20261231.htm", "htm").as_deref(),
            Some("acme-20261231.htm")
        );
        for bad in [
            "../secret.xml",
            "foo/bar/doc.xml",
            "doc.xml?token=1",
            "doc.xml#frag",
            "doc\\evil.xml",
            "doc.txt",
        ] {
            assert!(
                sanitize_sec_archive_filename(bad, "xml").is_none(),
                "must reject {bad}"
            );
        }
    }

    #[tokio::test]
    async fn sec_tools_reject_unequipped_calls() {
        let tools = BTreeSet::from([LIVE_TOOL_SEC_EDGAR.to_owned()]);
        let policy = BotEgressPolicy::local_only();
        for tool in [
            LIVE_TOOL_SEC_FINANCIALS,
            LIVE_TOOL_SEC_INSIDERS,
            LIVE_TOOL_SEC_FILING_SECTION,
        ] {
            let call = PlannedLiveToolCall {
                tool: tool.to_owned(),
                arguments: json!({"ticker": "ACME", "section": "10k_item_7"}),
            };
            let out = execute_live_tool(&call, &tools, &policy, &[]).await;
            assert!(!out.ok);
            assert_eq!(out.status_code, "tool_not_equipped");
        }
    }

    #[tokio::test]
    async fn sec_financials_insiders_and_filing_section_work_against_loopback_fixture() {
        use axum::{Router, routing::get};
        use tokio::net::TcpListener;

        let tickers = r#"{"0":{"cik_str":320193,"ticker":"ACME","title":"Acme Corp"}}"#;
        let submissions = r#"{
          "filings": {
            "recent": {
              "form": ["4", "10-K"],
              "filingDate": ["2026-12-16", "2026-02-12"],
              "accessionNumber": ["0000320193-26-000101", "0000320193-26-000012"],
              "primaryDocument": ["xslF345X05/form4.xml", "acme-20260131.htm"]
            }
          }
        }"#;
        let companyfacts = r#"{
          "cik": 320193,
          "entityName": "Acme Corp",
          "facts": {
            "us-gaap": {
              "Revenues": {
                "units": {
                  "USD": [
                    {"start":"2025-01-01","end":"2025-12-31","val":100000000,"accn":"0000320193-26-000012","fy":2025,"fp":"FY","form":"10-K","filed":"2026-02-12"}
                  ]
                }
              },
              "NetIncomeLoss": {
                "units": {
                  "USD": [
                    {"start":"2025-01-01","end":"2025-12-31","val":20000000,"accn":"0000320193-26-000012","fy":2025,"fp":"FY","form":"10-K","filed":"2026-02-12"}
                  ]
                }
              }
            }
          }
        }"#;
        let form4_xml = r#"<?xml version="1.0"?>
<ownershipDocument>
  <periodOfReport>2026-12-15</periodOfReport>
  <issuer><issuerCik>0000320193</issuerCik><issuerName>Acme Corp</issuerName><issuerTradingSymbol>ACME</issuerTradingSymbol></issuer>
  <reportingOwner>
    <reportingOwnerId><rptOwnerName>Jane Doe</rptOwnerName></reportingOwnerId>
    <reportingOwnerRelationship><isOfficer>1</isOfficer><officerTitle>CFO</officerTitle></reportingOwnerRelationship>
  </reportingOwner>
  <nonDerivativeTable>
    <nonDerivativeTransaction>
      <securityTitle><value>Common Stock</value></securityTitle>
      <transactionDate><value>2026-12-15</value></transactionDate>
      <transactionCoding><transactionCode>P</transactionCode></transactionCoding>
      <transactionAmounts>
        <transactionShares><value>1000</value></transactionShares>
        <transactionPricePerShare><value>150.25</value></transactionPricePerShare>
        <transactionAcquiredDisposedCode><value>A</value></transactionAcquiredDisposedCode>
      </transactionAmounts>
    </nonDerivativeTransaction>
  </nonDerivativeTable>
</ownershipDocument>"#;
        let html_10k = r#"<html><body>
<p>Item 7. Management's Discussion and Analysis</p>
<p>Consolidated revenue increased 14 percent year over year driven by recurring enterprise subscriptions, disciplined operating expense management, and improved gross margin expansion across all reporting segments.</p>
<p>Item 7A. Quantitative and Qualitative Disclosures</p>
</body></html>"#;

        let app = Router::new()
            .route(
                "/files/company_tickers.json",
                get(move || async move { tickers }),
            )
            .route(
                "/submissions/CIK0000320193.json",
                get(move || async move { submissions }),
            )
            .route(
                "/api/xbrl/companyfacts/CIK0000320193.json",
                get(move || async move { companyfacts }),
            )
            .route(
                "/Archives/edgar/data/320193/000032019326000101/form4.xml",
                get(move || async move { form4_xml }),
            )
            .route(
                "/Archives/edgar/data/320193/000032019326000012/acme-20260131.htm",
                get(move || async move { html_10k }),
            );

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let base = format!("http://{addr}");
        let policy = BotEgressPolicy::local_only();
        let ua = SecUserAgent::parse("TerminalQ-UnitTest/1.0 (ops@terminalq.org)").expect("ua");

        let fin = execute_sec_financials_with_bases(
            &json!({"ticker": "ACME"}),
            &policy,
            &ua,
            &base,
            &base,
            true,
            Instant::now(),
        )
        .await;
        assert!(fin.ok, "fin failed: {}", fin.summary);
        assert!(fin.content.contains("0000320193-26-000012"));
        assert!(fin.content.contains("us-gaap:Revenues"));

        let ins = execute_sec_insiders_with_bases(
            &json!({"ticker": "ACME", "limit": 2}),
            &policy,
            &ua,
            &base,
            &base,
            true,
            Instant::now(),
        )
        .await;
        assert!(ins.ok, "ins failed: {}", ins.summary);
        assert!(ins.content.contains("Jane Doe"));
        assert!(ins.content.contains("code P (A)"));

        let sec = execute_sec_filing_section_with_bases(
            &json!({"ticker": "ACME", "section": "10k_item_7", "max_chars": 1000}),
            &policy,
            &ua,
            &base,
            &base,
            true,
            Instant::now(),
        )
        .await;
        assert!(sec.ok, "sec failed: {}", sec.summary);
        assert!(
            sec.content
                .contains("Consolidated revenue increased 14 percent")
        );
        let env = sec.to_supplemental_evidence(
            0,
            1,
            RoomId::parse("room_test").expect("room"),
            PrincipalId::parse("owner_test").expect("owner"),
        );
        assert_eq!(env.kind, UntrustedEvidenceKind::ToolResult);
        assert!(env.content.contains("LIVE TOOL RESULT: sec_filing_section"));

        server.abort();
    }

    #[test]
    fn exhibit_99_1_matcher_excludes_99_2_and_99_10() {
        for ok in [
            "ex99-1.htm",
            "ex99_1.html",
            "ex991.htm",
            "exhibit99-1.htm",
            "exhibit99_1.htm",
            "exhibit99.1.html",
            "exhibit991.htm",
            "acme_99-1.htm",
            "d99.1.htm",
        ] {
            assert!(is_exhibit_99_1_filename(ok), "expected match for {ok}");
        }
        for bad in [
            "exhibit992.htm",
            "exhibit99-2.htm",
            "ex99-10.htm",
            "ex9912.htm",
            "ex99-11.html",
            "primary-8k.htm",
            "tm24199-1_8k.htm",
            "199-1.htm",
            "199_1.html",
            "r199.1.htm",
        ] {
            assert!(!is_exhibit_99_1_filename(bad), "must reject {bad}");
        }
    }

    #[tokio::test]
    async fn sec_insiders_bounds_attempts_and_preserves_failure_code() {
        use axum::{Router, http::StatusCode, routing::get};
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::net::TcpListener;

        let hits = Arc::new(AtomicUsize::new(0));
        let hits_c = Arc::clone(&hits);
        let submissions = r#"{
          "filings": {
            "recent": {
              "form": ["4", "4", "4", "4"],
              "filingDate": ["2026-12-16", "2026-12-15", "2026-12-14", "2026-12-13"],
              "accessionNumber": [
                "0000320193-26-000101",
                "0000320193-26-000102",
                "0000320193-26-000103",
                "0000320193-26-000104"
              ],
              "primaryDocument": ["f1.xml", "f2.xml", "f3.xml", "f4.xml"]
            }
          }
        }"#;
        let app = Router::new()
            .route(
                "/submissions/CIK0000320193.json",
                get(move || async move { submissions }),
            )
            .fallback(get(move || {
                let h = Arc::clone(&hits_c);
                async move {
                    h.fetch_add(1, Ordering::SeqCst);
                    (StatusCode::NOT_FOUND, "missing")
                }
            }));

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let base = format!("http://{addr}");
        let policy = BotEgressPolicy::local_only();
        let ua = SecUserAgent::parse("TerminalQ-UnitTest/1.0 (ops@terminalq.org)").expect("ua");
        let out = execute_sec_insiders_with_bases(
            &json!({"cik": "0000320193", "limit": 2}),
            &policy,
            &ua,
            &base,
            &base,
            true,
            Instant::now(),
        )
        .await;
        assert!(!out.ok);
        assert_eq!(out.status_code, "http_status_error");
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        server.abort();
    }

    #[tokio::test]
    async fn sec_exhibit_99_1_surfaces_index_json_fetch_and_parse_errors() {
        use axum::{Router, routing::get};
        use tokio::net::TcpListener;

        let submissions = r#"{
          "filings": {
            "recent": {
              "form": ["8-K"],
              "filingDate": ["2026-10-30"],
              "accessionNumber": ["0000320193-26-000088"],
              "primaryDocument": ["acme-8k.htm"]
            }
          }
        }"#;
        let app = Router::new()
            .route(
                "/submissions/CIK0000320193.json",
                get(move || async move { submissions }),
            )
            .route(
                "/Archives/edgar/data/320193/000032019326000088/index.json",
                get(|| async { "{not valid json" }),
            );
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let base = format!("http://{addr}");
        let policy = BotEgressPolicy::local_only();
        let ua = SecUserAgent::parse("TerminalQ-UnitTest/1.0 (ops@terminalq.org)").expect("ua");
        let out = execute_sec_filing_section_with_bases(
            &json!({"cik": "0000320193", "section": "8k_exhibit_99_1"}),
            &policy,
            &ua,
            &base,
            &base,
            true,
            Instant::now(),
        )
        .await;
        assert!(!out.ok);
        assert_eq!(out.status_code, "parse_error");
        server.abort();
    }

    #[test]
    fn format_normalized_companyfacts_keeps_newest_periods_and_all_citations() {
        let companyfacts = r#"{
          "cik": 320193,
          "entityName": "Acme Corp",
          "facts": {
            "us-gaap": {
              "Revenues": {
                "units": {
                  "USD": [
                    {"start":"2020-01-01","end":"2020-12-31","val":1000,"accn":"0000320193-21-000001","fy":2020,"fp":"FY","form":"10-K","filed":"2021-02-01"},
                    {"start":"2021-01-01","end":"2021-12-31","val":2000,"accn":"0000320193-22-000001","fy":2021,"fp":"FY","form":"10-K","filed":"2022-02-01"},
                    {"start":"2022-01-01","end":"2022-12-31","val":3000,"accn":"0000320193-23-000001","fy":2022,"fp":"FY","form":"10-K","filed":"2023-02-01"},
                    {"start":"2023-01-01","end":"2023-12-31","val":4000,"accn":"0000320193-24-000001","fy":2023,"fp":"FY","form":"10-K","filed":"2024-02-01"},
                    {"start":"2024-01-01","end":"2024-12-31","val":5000,"accn":"0000320193-25-000001","fy":2024,"fp":"FY","form":"10-K","filed":"2025-02-01"},
                    {"start":"2024-04-01","end":"2024-06-30","val":1100,"accn":"0000320193-24-000010","fy":2024,"fp":"Q2","form":"10-Q","filed":"2024-08-01"},
                    {"start":"2024-07-01","end":"2024-09-30","val":1200,"accn":"0000320193-24-000011","fy":2024,"fp":"Q3","form":"10-Q","filed":"2024-11-01"},
                    {"start":"2025-01-01","end":"2025-03-31","val":1300,"accn":"0000320193-25-000010","fy":2025,"fp":"Q1","form":"10-Q","filed":"2025-05-01"},
                    {"start":"2025-04-01","end":"2025-06-30","val":1400,"accn":"0000320193-25-000011","fy":2025,"fp":"Q2","form":"10-Q","filed":"2025-08-01"},
                    {"start":"2025-07-01","end":"2025-09-30","val":1500,"accn":"0000320193-25-000012","fy":2025,"fp":"Q3","form":"10-Q","filed":"2025-11-01"},
                    {"start":"2025-10-01","end":"2025-12-31","val":1600,"accn":"0000320193-26-000010","fy":2025,"fp":"Q4","form":"10-Q","filed":"2026-02-01"}
                  ]
                }
              },
              "NetCashProvidedByUsedInOperatingActivities": {
                "units": {
                  "USD": [
                    {"start":"2024-01-01","end":"2024-12-31","val":1200,"accn":"0000320193-25-000001","fy":2024,"fp":"FY","form":"10-K","filed":"2025-02-01"}
                  ]
                }
              },
              "PaymentsToAcquirePropertyPlantAndEquipment": {
                "units": {
                  "USD": [
                    {"start":"2024-01-01","end":"2024-12-31","val":200,"accn":"0000320193-25-000001","fy":2024,"fp":"FY","form":"10-K","filed":"2025-02-01"}
                  ]
                }
              }
            }
          }
        }"#;
        let facts = normalize_companyfacts_json(companyfacts).expect("normalize");
        let rendered = format_normalized_companyfacts("ACME", "Acme Corp", &facts);

        // Must render the 3 newest annual periods in newest-first order and omit FY2020/FY2021.
        let fy2024_pos = rendered
            .find("Annual | FY2024 FY | end 2024-12-31")
            .expect("FY2024 present");
        let fy2023_pos = rendered
            .find("Annual | FY2023 FY | end 2023-12-31")
            .expect("FY2023 present");
        let fy2022_pos = rendered
            .find("Annual | FY2022 FY | end 2022-12-31")
            .expect("FY2022 present");
        assert!(fy2024_pos < fy2023_pos && fy2023_pos < fy2022_pos);
        assert!(!rendered.contains("Annual | FY2020"));
        assert!(!rendered.contains("Annual | FY2021"));

        // Must render the 4 newest quarters and omit the 2 oldest quarters.
        assert!(rendered.contains("Quarterly | FY2025 Q4 | end 2025-12-31"));
        assert!(rendered.contains("Quarterly | FY2025 Q3 | end 2025-09-30"));
        assert!(rendered.contains("Quarterly | FY2025 Q2 | end 2025-06-30"));
        assert!(rendered.contains("Quarterly | FY2025 Q1 | end 2025-03-31"));
        assert!(!rendered.contains("end 2024-09-30"));
        assert!(!rendered.contains("end 2024-06-30"));

        // Derived Free Cash Flow must include BOTH operating cash flow and CapEx citations.
        let fcf_line = rendered
            .lines()
            .find(|l| l.contains("Free Cash Flow: 1000.00 USD"))
            .expect("FCF line present");
        assert!(
            fcf_line.contains("us-gaap:NetCashProvidedByUsedInOperatingActivities"),
            "missing operating cash flow citation in: {fcf_line}"
        );
        assert!(
            fcf_line.contains("us-gaap:PaymentsToAcquirePropertyPlantAndEquipment"),
            "missing CapEx citation in: {fcf_line}"
        );
        assert!(
            fcf_line.contains("; "),
            "citations must be joined with '; ': {fcf_line}"
        );
    }

    fn build_yahoo_chart_fixture(
        symbol: &str,
        name: &str,
        range: &str,
        currency: &str,
        sessions: &[(i64, f64, f64, f64, f64, u64)],
    ) -> String {
        let ts: Vec<i64> = sessions.iter().map(|s| s.0).collect();
        let opens: Vec<f64> = sessions.iter().map(|s| s.1).collect();
        let highs: Vec<f64> = sessions.iter().map(|s| s.2).collect();
        let lows: Vec<f64> = sessions.iter().map(|s| s.3).collect();
        let closes: Vec<f64> = sessions.iter().map(|s| s.4).collect();
        let volumes: Vec<u64> = sessions.iter().map(|s| s.5).collect();
        json!({
            "chart": {
                "result": [{
                    "meta": {
                        "symbol": symbol,
                        "longName": name,
                        "currency": currency,
                        "instrumentType": "EQUITY",
                        "gmtoffset": 0,
                        "priceHint": 2,
                        "range": range,
                        "dataGranularity": "1d"
                    },
                    "timestamp": ts,
                    "indicators": {
                        "quote": [{
                            "open": opens,
                            "high": highs,
                            "low": lows,
                            "close": closes,
                            "volume": volumes
                        }]
                    }
                }],
                "error": null
            }
        })
        .to_string()
    }

    #[tokio::test]
    async fn quant_and_compare_tools_enforce_equip_egress_and_argument_validation() {
        let mut tools = BTreeSet::from([LIVE_TOOL_MARKET_HISTORY.to_owned()]);
        let offline = BotEgressPolicy::local_only();
        let restricted = BotEgressPolicy::allowlist(["example.org"]);

        for (tool, args) in [
            (LIVE_TOOL_QUANT_METRICS, json!({"symbol": "NVDA"})),
            (
                LIVE_TOOL_COMPARE_TICKERS,
                json!({"symbols": ["NVDA", "AMD"]}),
            ),
        ] {
            let call = PlannedLiveToolCall {
                tool: tool.to_owned(),
                arguments: args.clone(),
            };
            let unequipped = execute_live_tool(&call, &tools, &offline, &[]).await;
            assert!(!unequipped.ok);
            assert_eq!(unequipped.status_code, "tool_not_equipped");

            tools.insert(tool.to_owned());
            for (policy, expected_code) in [
                (&offline, "internet_disabled"),
                (&restricted, "domain_not_allowlisted"),
            ] {
                let denied = execute_live_tool(&call, &tools, policy, &[]).await;
                assert!(!denied.ok);
                assert_eq!(denied.status_code, expected_code);
            }
        }

        // Invalid quant_metrics arguments fail closed without network access.
        for (args, expected_code) in [
            (json!({"symbol": "BAD TICKER"}), "invalid_symbol"),
            (json!({"symbol": "../etc/passwd"}), "invalid_symbol"),
            (json!({"symbol": "NVDA", "range": "5y"}), "invalid_range"),
            (
                json!({"symbol": "NVDA", "risk_free_annual_rate": "0.04"}),
                "invalid_risk_free_rate",
            ),
        ] {
            let call = PlannedLiveToolCall {
                tool: LIVE_TOOL_QUANT_METRICS.to_owned(),
                arguments: args,
            };
            let out = execute_live_tool(&call, &tools, &offline, &[]).await;
            assert!(!out.ok);
            assert_eq!(out.status_code, expected_code);
        }

        // Invalid compare_tickers arguments fail closed without network access.
        for (args, expected_code) in [
            (json!({"symbols": ["NVDA"]}), "invalid_symbols"),
            (json!({"symbols": ["NVDA", "nvda"]}), "invalid_symbols"),
            (
                json!({"symbols": ["A", "B", "C", "D", "E", "F"]}),
                "invalid_symbols",
            ),
            (json!({"symbols": ["NVDA", "BAD$"]}), "invalid_symbols"),
            (
                json!({"symbols": ["NVDA", "AMD"], "range": "2y"}),
                "invalid_range",
            ),
            (
                json!({"symbols": ["NVDA", "AMD"], "risk_free_annual_rate": true}),
                "invalid_risk_free_rate",
            ),
            (
                json!({"symbols": ["NVDA", "AMD"], "benchmark_symbol": "SPY"}),
                "invalid_benchmark_symbol",
            ),
        ] {
            let call = PlannedLiveToolCall {
                tool: LIVE_TOOL_COMPARE_TICKERS.to_owned(),
                arguments: args,
            };
            let out = execute_live_tool(&call, &tools, &offline, &[]).await;
            assert!(!out.ok);
            assert_eq!(out.status_code, expected_code);
        }
    }

    #[tokio::test]
    async fn quant_metrics_returns_formula_ids_and_handles_short_series_cleanly() {
        use axum::{Router, routing::get};
        use tokio::net::TcpListener;

        // 2026-01-02T16:00:00Z = 1767369600
        let start_ts = 1_767_369_600_i64;
        let full_sessions: Vec<(i64, f64, f64, f64, f64, u64)> = (0..60_i64)
            .map(|i| {
                let ts = start_ts + i * 86_400;
                let base = 100.0 + (i as f64) * 0.5 + if i % 2 == 0 { 1.2 } else { -0.8 };
                (ts, base - 0.5, base + 1.5, base - 1.2, base, 1_000_000)
            })
            .collect();
        let short_sessions: Vec<(i64, f64, f64, f64, f64, u64)> =
            full_sessions.iter().take(10).copied().collect();

        let full_body =
            build_yahoo_chart_fixture("NVDA", "NVIDIA Corp.", "3mo", "USD", &full_sessions);
        let short_body =
            build_yahoo_chart_fixture("TINY", "Tiny Corp.", "1mo", "USD", &short_sessions);

        let app = Router::new()
            .route(
                "/v8/finance/chart/NVDA",
                get(move || async move { full_body.clone() }),
            )
            .route(
                "/v8/finance/chart/TINY",
                get(move || async move { short_body.clone() }),
            );
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let base = format!("http://{addr}");
        let policy = BotEgressPolicy::local_only();

        let full = execute_quant_metrics_with_base(
            &json!({"symbol": "nvda", "range": "3mo", "risk_free_annual_rate": 0.04}),
            &policy,
            &base,
            true,
            Instant::now(),
        )
        .await;
        assert!(full.ok, "full quant_metrics failed: {}", full.summary);
        assert!(full.content.contains("window 2026-01-02 to 2026-03-02"));
        assert!(full.content.contains("risk_free_annual_rate=0.0400"));
        for formula_id in [
            "sma.v1",
            "ema.v1",
            "wilder_rsi.v1",
            "macd.v1",
            "bollinger_bands.v1",
            "atr.v1",
            "annualized_volatility.v1",
            "max_drawdown.v1",
            "sharpe_ratio.v1",
            "sortino_ratio.v1",
        ] {
            assert!(
                full.content.contains(formula_id),
                "missing {formula_id} in:\n{}",
                full.content
            );
        }
        assert!(full.content.contains(PRICE_RETURN_DISCLAIMER));
        assert!(!full.content.contains("insufficient_data"));
        assert!(!full.content.contains("NaN"));
        assert!(!full.content.contains("inf"));

        let short = execute_quant_metrics_with_base(
            &json!({"symbol": "TINY", "range": "1mo"}),
            &policy,
            &base,
            true,
            Instant::now(),
        )
        .await;
        assert!(short.ok, "short quant_metrics failed: {}", short.summary);
        assert!(
            short
                .content
                .contains("insufficient_data (required 20, actual 10)")
        );
        assert!(
            short
                .content
                .contains("insufficient_data (required 50, actual 10)")
        );
        assert!(
            short
                .content
                .contains("insufficient_data (required 12, actual 10)")
        );
        assert!(
            short
                .content
                .contains("insufficient_data (required 26, actual 10)")
        );
        assert!(
            short
                .content
                .contains("insufficient_data (required 15, actual 10)")
        );
        assert!(
            short
                .content
                .contains("insufficient_data (required 34, actual 10)")
        );
        assert!(short.content.contains("annualized_volatility.v1"));
        assert!(short.content.contains("max_drawdown.v1"));
        assert!(short.content.contains(PRICE_RETURN_DISCLAIMER));
        assert!(!short.content.contains("NaN"));

        server.abort();
    }

    #[tokio::test]
    async fn compare_tickers_aligns_mismatched_sessions_and_reports_omitted_counts() {
        use axum::{Router, routing::get};
        use tokio::net::TcpListener;

        // 2026-01-02T16:00:00Z = 1767369600
        let d = |offset: i64| 1_767_369_600_i64 + offset * 86_400;
        let bar =
            |offset: i64, close: f64| (d(offset), close, close + 1.0, close - 1.0, close, 500_000);

        // Union (6 days): d0, d1, d2, d3, d4, d5
        // Intersection (4 days): d0, d2, d3, d5 (omitted_sessions_count=2)
        let nvda_body = build_yahoo_chart_fixture(
            "NVDA",
            "NVIDIA Corp.",
            "3mo",
            "USD",
            &[
                bar(0, 100.0),
                bar(1, 105.0), // omitted: missing in AMD
                bar(2, 110.0),
                bar(3, 99.0),
                bar(5, 121.0),
            ],
        );
        let amd_body = build_yahoo_chart_fixture(
            "AMD",
            "Advanced Micro Devices",
            "3mo",
            "USD",
            &[
                bar(0, 200.0),
                bar(2, 210.0),
                bar(3, 210.0),
                bar(4, 215.0), // omitted: missing in NVDA
                bar(5, 180.0),
            ],
        );
        let spy_body = build_yahoo_chart_fixture(
            "SPY",
            "SPDR S&P 500",
            "3mo",
            "USD",
            &[
                bar(0, 500.0),
                bar(2, 510.0),
                bar(3, 500.0),
                bar(4, 505.0), // omitted: missing in NVDA
                bar(5, 525.0),
            ],
        );

        let app = Router::new()
            .route(
                "/v8/finance/chart/NVDA",
                get(move || async move { nvda_body.clone() }),
            )
            .route(
                "/v8/finance/chart/AMD",
                get(move || async move { amd_body.clone() }),
            )
            .route(
                "/v8/finance/chart/SPY",
                get(move || async move { spy_body.clone() }),
            );
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let base = format!("http://{addr}");
        let policy = BotEgressPolicy::local_only();
        let out = execute_compare_tickers_with_base(
            &json!({
                "symbols": ["nvda", "AMD", "SPY", "amd"],
                "range": "3mo",
                "risk_free_annual_rate": 0.04,
                "benchmark_symbol": "spy"
            }),
            &policy,
            &base,
            true,
            Instant::now(),
        )
        .await;
        assert!(out.ok, "compare_tickers failed: {}", out.summary);
        assert!(out.content.contains("tq.compare.base100.v1"));
        assert!(out.content.contains("union_sessions=6"));
        assert!(out.content.contains("aligned_sessions=4"));
        assert!(out.content.contains("omitted_sessions_count=2"));
        assert!(out.content.contains("window 2026-01-02 to 2026-01-07"));
        assert!(
            out.content
                .contains("Series NVDA | original=5 aligned=4 omitted=1")
        );
        assert!(out.content.contains("index_end=121.00 | return=+21.00%"));
        assert!(out.content.contains("index_end=90.00 | return=−10.00%"));
        assert!(out.content.contains("Beta [beta.v1]"));
        assert!(out.content.contains("correlation_matrix.v1"));
        assert!(out.content.contains(PRICE_RETURN_DISCLAIMER));
        assert!(!out.content.contains("NaN"));
        assert!(!out.content.contains("inf"));

        let env = out.to_supplemental_evidence(
            0,
            1,
            RoomId::parse("room_test").expect("room"),
            PrincipalId::parse("owner_test").expect("owner"),
        );
        assert_eq!(env.kind, UntrustedEvidenceKind::ToolResult);
        assert!(env.content.contains("LIVE TOOL RESULT: compare_tickers"));

        server.abort();
    }

    #[test]
    fn parse_yahoo_ohlcv_bars_preserves_subunit_currency_casing() {
        let raw = r#"{
          "chart": {
            "result": [{
              "meta": {
                "symbol": "SHEL.L",
                "instrumentType": "EQUITY",
                "currency": "GBp",
                "range": "1mo",
                "dataGranularity": "1d",
                "gmtoffset": 0,
                "priceHint": 2
              },
              "timestamp": [1767312000, 1767398400],
              "indicators": {
                "quote": [{
                  "open": [2500.0, 2510.0],
                  "high": [2520.0, 2530.0],
                  "low": [2490.0, 2500.0],
                  "close": [2515.0, 2525.0],
                  "volume": [1000, 1200]
                }]
              }
            }],
            "error": null
          }
        }"#;
        let fetched = DateTime::parse_from_rfc3339("2026-12-31T00:00:00Z")
            .expect("ts")
            .with_timezone(&Utc);
        let parsed = parse_yahoo_ohlcv_bars("SHEL.L", "1mo", raw, fetched).expect("parse GBp");
        assert_eq!(parsed.currency, "GBp");
        assert_ne!(parsed.currency, "GBP");
    }
}
