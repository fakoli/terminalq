//! Isolated SQLite sidecar store for the maintained Skills, Plugins, and MCPs
//! catalog plus per-bot RPG Character Sheet loadouts, egress policies, and
//! proactive bot heartbeat configurations.
//!
//! Stored in `bot_extensions.sqlite3` alongside `store.sqlite3` (or in-memory
//! for ephemeral test servers) so existing `STORE_SCHEMA_VERSION = 6` tables
//! remain untouched and upgrades never break backup/migration invariants.

#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::path::Path;
use std::str::FromStr;
use std::time::SystemTime;

use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use sqlx::Row;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions};
use terminalq_domain::bot::BotOutputType;
use terminalq_runtime::harness::{
    AssembledPromptLayers, DEFAULT_CONTEXT_WINDOW_TOKENS, MAX_CONTEXT_WINDOW_TOKENS,
    PromptSkillLayer, StructuredPromptInput, assemble_prompt_layers, clamp_context_window_tokens,
};

use crate::bot_egress::{BotEgressPolicy, EgressMode, normalize_domain_list};
use crate::bot_tools_live::{
    LIVE_TOOL_CALC, LIVE_TOOL_COMPARE_TICKERS, LIVE_TOOL_FRED_MACRO, LIVE_TOOL_MARKET_HISTORY,
    LIVE_TOOL_MARKET_QUOTES, LIVE_TOOL_QUANT_METRICS, LIVE_TOOL_SEC_EDGAR,
    LIVE_TOOL_SEC_FILING_SECTION, LIVE_TOOL_SEC_FINANCIALS, LIVE_TOOL_SEC_INSIDERS,
    LIVE_TOOL_WEB_FETCH, LIVE_TOOL_WEB_SEARCH,
};
use crate::mcp_bridge::{MAX_MCP_TIMEOUT_MS, MIN_MCP_TIMEOUT_MS, McpServerConfig, McpTransport};

/// Minimum allowed heartbeat interval in seconds (60-second floor to prevent busy-loops).
pub const MIN_HEARTBEAT_INTERVAL_SECONDS: u64 = 60;
/// Maximum allowed heartbeat interval in seconds (24 hours).
pub const MAX_HEARTBEAT_INTERVAL_SECONDS: u64 = 86_400;
/// Default heartbeat interval for General Assistant (15 minutes).
pub const DEFAULT_HEARTBEAT_INTERVAL_SECONDS: u64 = 900;

const fn default_context_window_tokens() -> u64 {
    DEFAULT_CONTEXT_WINDOW_TOKENS
}

/// Built-in tool descriptor exposed in the catalog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogToolDescriptor {
    pub id: String,
    pub name: String,
    pub category: String,
    pub summary: String,
    pub requires_internet: bool,
    pub builtin: bool,
}

/// Maintained Skill catalog entry (injects structured operational guidance into a bot's prompt).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogSkillRecord {
    pub id: String,
    pub name: String,
    pub category: String,
    pub summary: String,
    pub prompt_markdown: String,
    pub tags: Vec<String>,
    pub builtin: bool,
    pub enabled: bool,
    pub created_at: String,
    pub updated_at: String,
}

/// Maintained Plugin catalog entry (bundles tools, skills, MCPs, and suggested domains).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogPluginRecord {
    pub id: String,
    pub name: String,
    pub category: String,
    pub summary: String,
    pub tool_ids: Vec<String>,
    pub skill_ids: Vec<String>,
    pub mcp_ids: Vec<String>,
    pub default_domains: Vec<String>,
    pub builtin: bool,
    pub enabled: bool,
    pub created_at: String,
    pub updated_at: String,
}

/// Maintained MCP Server catalog entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogMcpRecord {
    pub id: String,
    pub name: String,
    pub category: String,
    pub summary: String,
    pub transport: McpTransport,
    pub endpoint_or_command: String,
    pub args: Vec<String>,
    pub allowed_tools: Vec<String>,
    pub read_only: bool,
    pub allow_loopback: bool,
    pub timeout_ms: u64,
    pub builtin: bool,
    pub enabled: bool,
    pub created_at: String,
    pub updated_at: String,
}

impl CatalogMcpRecord {
    pub fn to_bridge_config(&self) -> McpServerConfig {
        McpServerConfig {
            id: self.id.clone(),
            name: self.name.clone(),
            transport: self.transport,
            endpoint_or_command: self.endpoint_or_command.clone(),
            args: self.args.clone(),
            allowed_tools: self.allowed_tools.clone(),
            read_only: self.read_only,
            allow_loopback: self.allow_loopback,
            timeout_ms: self
                .timeout_ms
                .clamp(MIN_MCP_TIMEOUT_MS, MAX_MCP_TIMEOUT_MS),
        }
    }
}

/// Functional RPG-style behavioral attributes (0..=100 each) that calibrate a
/// bot's analytical posture, prompt directives, and tool eagerness.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BotAttributes {
    /// Strictness of factual grounding, source attribution, and numeric precision.
    pub rigor: u8,
    /// Analytical thoroughness vs. brief direct answers.
    pub depth: u8,
    /// Willingness to challenge consensus, probe tail risks, and surface dissent.
    pub skepticism: u8,
    /// Proactiveness in invoking live web, finance, calculation, and MCP tools.
    pub tool_initiative: u8,
}

impl Default for BotAttributes {
    fn default() -> Self {
        Self {
            rigor: 70,
            depth: 65,
            skepticism: 55,
            tool_initiative: 60,
        }
    }
}

impl BotAttributes {
    pub fn clamped(self) -> Self {
        Self {
            rigor: self.rigor.min(100),
            depth: self.depth.min(100),
            skepticism: self.skepticism.min(100),
            tool_initiative: self.tool_initiative.min(100),
        }
    }
}

/// Per-bot proactive heartbeat loop configuration and telemetry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotHeartbeatConfig {
    pub enabled: bool,
    pub interval_seconds: u64,
    pub prompt: String,
    /// When true, quiet "nothing changed" ticks are logged without posting chat noise.
    pub suppress_noop: bool,
    /// Lifecycle status: `"active"` | `"paused"` | `"off"`.
    pub status: String,
    pub last_checked_at: Option<String>,
    pub last_fired_at: Option<String>,
    pub last_outcome: Option<String>,
    pub fire_count: u64,
    pub noop_count: u64,
}

impl Default for BotHeartbeatConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            interval_seconds: DEFAULT_HEARTBEAT_INTERVAL_SECONDS,
            prompt: "Check if there are open questions, unresolved threads, or genuinely useful new updates for this room. Stay quiet if nothing meaningful has changed.".to_owned(),
            suppress_noop: true,
            status: "off".to_owned(),
            last_checked_at: None,
            last_fired_at: None,
            last_outcome: None,
            fire_count: 0,
            noop_count: 0,
        }
    }
}

/// Durable per-bot character sheet loadout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotLoadoutRecord {
    pub bot_id: String,
    pub avatar_character: String,
    pub attributes: BotAttributes,
    #[serde(default = "default_context_window_tokens")]
    pub context_window_tokens: u64,
    pub internet_enabled: bool,
    pub egress_mode: EgressMode,
    pub egress_domains: Vec<String>,
    pub tool_ids: Vec<String>,
    pub skill_ids: Vec<String>,
    pub plugin_ids: Vec<String>,
    pub mcp_ids: Vec<String>,
    pub heartbeat: BotHeartbeatConfig,
    pub updated_at: String,
}

impl BotLoadoutRecord {
    pub fn default_for_bot(bot_id: &str, now_utc: &str) -> Self {
        Self {
            bot_id: bot_id.to_owned(),
            avatar_character: default_avatar_for_bot_id(bot_id).to_owned(),
            attributes: BotAttributes::default(),
            context_window_tokens: DEFAULT_CONTEXT_WINDOW_TOKENS,
            internet_enabled: false,
            egress_mode: EgressMode::Denylist,
            egress_domains: Vec::new(),
            tool_ids: vec!["document_retrieve".to_owned(), LIVE_TOOL_CALC.to_owned()],
            skill_ids: Vec::new(),
            plugin_ids: Vec::new(),
            mcp_ids: Vec::new(),
            heartbeat: BotHeartbeatConfig::default(),
            updated_at: now_utc.to_owned(),
        }
    }

    pub fn egress_policy(&self) -> BotEgressPolicy {
        BotEgressPolicy {
            internet_enabled: self.internet_enabled,
            mode: self.egress_mode,
            domains: normalize_domain_list(self.egress_domains.iter().cloned()),
        }
    }
}

/// Unified catalog snapshot returned by `GET /api/v1/catalog`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionsCatalogSnapshot {
    pub tools: Vec<CatalogToolDescriptor>,
    pub skills: Vec<CatalogSkillRecord>,
    pub plugins: Vec<CatalogPluginRecord>,
    pub mcps: Vec<CatalogMcpRecord>,
}

/// Resolved effective runtime capabilities for a bot turn after expanding plugins.
#[derive(Debug, Clone)]
pub struct ResolvedBotLoadout {
    pub loadout: BotLoadoutRecord,
    pub effective_tool_ids: BTreeSet<String>,
    pub effective_skills: Vec<CatalogSkillRecord>,
    pub effective_mcps: Vec<CatalogMcpRecord>,
    pub effective_egress_policy: BotEgressPolicy,
}

impl ResolvedBotLoadout {
    /// Builds the behavioral attribute calibration and internet access posture
    /// block used in the specialty prompt layer.
    pub fn calibration_directive_text(&self) -> Option<String> {
        let attrs = self.loadout.attributes.clamped();
        let mut directives: Vec<String> = Vec::new();
        if attrs.rigor >= 80 {
            directives.push("High Rigor: Distinguish verified observations from interpretation; never guess prices, dates, or quotes.".to_owned());
        } else if attrs.rigor <= 35 {
            directives.push("Flexible Rigor: Prioritize fast brainstorming and conversational clarity while flagging estimates.".to_owned());
        }
        if attrs.depth >= 80 {
            directives.push("High Depth: Provide structured multi-factor analysis, second-order effects, and concrete catalysts.".to_owned());
        } else if attrs.depth <= 35 {
            directives.push(
                "Concise Mode: Keep responses crisp, direct, and limited to the core takeaway."
                    .to_owned(),
            );
        }
        if attrs.skepticism >= 80 {
            directives.push("High Skepticism: Actively stress-test assumptions, highlight tail risks, and surface counter-arguments.".to_owned());
        } else if attrs.skepticism <= 35 {
            directives.push(
                "Constructive Posture: Focus on helpful synthesis and actionable paths forward."
                    .to_owned(),
            );
        }
        if self.loadout.internet_enabled {
            let egress_desc = match self.loadout.egress_mode {
                EgressMode::Allowlist => format!(
                    "Internet Access enabled (allowlist: {}).",
                    if self.loadout.egress_domains.is_empty() {
                        "none configured".to_owned()
                    } else {
                        self.loadout.egress_domains.join(", ")
                    }
                ),
                EgressMode::Denylist | EgressMode::Unrestricted => {
                    "Internet Access enabled (public web with SSRF guard).".to_owned()
                }
            };
            directives.push(egress_desc);
        }
        if directives.is_empty() {
            return None;
        }
        Some(format!(
            "Calibration — Rigor {}/100, Depth {}/100, Skepticism {}/100, Tool Initiative {}/100\n{}",
            attrs.rigor,
            attrs.depth,
            attrs.skepticism,
            attrs.tool_initiative,
            directives
                .iter()
                .map(|d| format!("- {d}"))
                .collect::<Vec<_>>()
                .join("\n")
        ))
    }

    /// Assembles cleanly separated prompt layers (mandated, platform, specialty
    /// role/calibration/skills, and lower-priority user instructions) along with
    /// the automatically padded context-window budget.
    pub fn assemble_prompt_layers(
        &self,
        display_name: &str,
        role: &str,
        base_instructions: &str,
        output_type: BotOutputType,
        is_coordinator_synthesis: bool,
    ) -> AssembledPromptLayers {
        let skills = self
            .effective_skills
            .iter()
            .map(|skill| PromptSkillLayer {
                id: skill.id.clone(),
                name: skill.name.clone(),
                prompt_markdown: skill.prompt_markdown.clone(),
            })
            .collect();
        assemble_prompt_layers(
            &StructuredPromptInput {
                display_name: Some(display_name.trim().to_owned()),
                role: Some(role.trim().to_owned()),
                calibration: self.calibration_directive_text(),
                skills,
                user_instructions: base_instructions.trim().to_owned(),
                output_type,
                is_coordinator_synthesis,
            },
            self.loadout.context_window_tokens,
            Some(MAX_CONTEXT_WINDOW_TOKENS),
        )
    }

    /// Composes the effective system instructions by combining the bot's base
    /// system prompt with RPG attribute calibration directives and equipped
    /// skill operational playbooks.
    pub fn compose_effective_instructions(&self, base_instructions: &str) -> String {
        let mut sections = vec![base_instructions.trim().to_owned()];

        if let Some(cal) = self.calibration_directive_text() {
            sections.push(format!("[BOT CALIBRATION]\n{cal}"));
        }

        if !self.effective_skills.is_empty() {
            let mut skill_blocks = Vec::new();
            for skill in &self.effective_skills {
                skill_blocks.push(format!(
                    "### Skill: {}\n{}",
                    skill.name,
                    skill.prompt_markdown.trim()
                ));
            }
            sections.push(format!("[EQUIPPED SKILLS]\n{}", skill_blocks.join("\n\n")));
        }

        let joined = sections.join("\n\n");
        joined.chars().take(15_500).collect()
    }
}

/// Returns the static built-in tool descriptors maintained by TerminalQ.
pub fn builtin_tool_descriptors() -> Vec<CatalogToolDescriptor> {
    vec![
        CatalogToolDescriptor {
            id: LIVE_TOOL_WEB_SEARCH.to_owned(),
            name: "Web Search".to_owned(),
            category: "internet".to_owned(),
            summary: "Search public sites allowed by this bot’s website rules.".to_owned(),
            requires_internet: true,
            builtin: true,
        },
        CatalogToolDescriptor {
            id: LIVE_TOOL_WEB_FETCH.to_owned(),
            name: "Web Page Reader".to_owned(),
            category: "internet".to_owned(),
            summary: "Read public articles, press releases and data from permitted websites.".to_owned(),
            requires_internet: true,
            builtin: true,
        },
        CatalogToolDescriptor {
            id: LIVE_TOOL_MARKET_QUOTES.to_owned(),
            name: "Market quotes".to_owned(),
            category: "finance".to_owned(),
            summary: "Look up stock, ETF and index prices on Yahoo Finance. Quotes may be delayed.".to_owned(),
            requires_internet: true,
            builtin: true,
        },
        CatalogToolDescriptor {
            id: LIVE_TOOL_MARKET_HISTORY.to_owned(),
            name: "Price history".to_owned(),
            category: "finance".to_owned(),
            summary: "Compare daily stock or ETF closes over one month to one year. Yahoo Finance receives the ticker and period. Anyone in the room can see the answer.".to_owned(),
            requires_internet: true,
            builtin: true,
        },
        CatalogToolDescriptor {
            id: LIVE_TOOL_QUANT_METRICS.to_owned(),
            name: "Quant metrics".to_owned(),
            category: "finance".to_owned(),
            summary: "Compute technical indicators (SMA-20/50, EMA-12/26, Wilder RSI-14, MACD, Bollinger Bands, ATR-14) and risk statistics (volatility, max drawdown, Sharpe, Sortino) from daily Yahoo Finance OHLCV bars. Price-return basis only.".to_owned(),
            requires_internet: true,
            builtin: true,
        },
        CatalogToolDescriptor {
            id: LIVE_TOOL_COMPARE_TICKERS.to_owned(),
            name: "Compare tickers".to_owned(),
            category: "finance".to_owned(),
            summary: "Align 2 to 5 stock or ETF daily close series on shared sessions, index each to 100.0, and compute returns, volatility, max drawdown, Sharpe, Sortino, optional benchmark beta, and pairwise correlation from Yahoo Finance.".to_owned(),
            requires_internet: true,
            builtin: true,
        },
        CatalogToolDescriptor {
            id: LIVE_TOOL_FRED_MACRO.to_owned(),
            name: "FRED Macro Data".to_owned(),
            category: "finance".to_owned(),
            summary: "Pull latest Federal Reserve FRED macro series (DGS10, DGS2, FEDFUNDS, CPIAUCSL, UNRATE, VIXCLS).".to_owned(),
            requires_internet: true,
            builtin: true,
        },
        CatalogToolDescriptor {
            id: LIVE_TOOL_SEC_EDGAR.to_owned(),
            name: "SEC EDGAR Filings".to_owned(),
            category: "finance".to_owned(),
            summary: "Inspect recent 10-K, 10-Q, and 8-K filings directly from data.sec.gov.".to_owned(),
            requires_internet: true,
            builtin: true,
        },
        CatalogToolDescriptor {
            id: LIVE_TOOL_SEC_FINANCIALS.to_owned(),
            name: "SEC XBRL Financials".to_owned(),
            category: "finance".to_owned(),
            summary: "Normalize SEC EDGAR XBRL companyfacts statements, margins, FCF, debt, and diluted shares with accession citations.".to_owned(),
            requires_internet: true,
            builtin: true,
        },
        CatalogToolDescriptor {
            id: LIVE_TOOL_SEC_INSIDERS.to_owned(),
            name: "SEC Form 4 Insiders".to_owned(),
            category: "finance".to_owned(),
            summary: "Parse recent SEC Form 4 insider acquisitions and dispositions with transaction codes and derivative flags.".to_owned(),
            requires_internet: true,
            builtin: true,
        },
        CatalogToolDescriptor {
            id: LIVE_TOOL_SEC_FILING_SECTION.to_owned(),
            name: "SEC Filing Section Excerpt".to_owned(),
            category: "finance".to_owned(),
            summary: "Extract bounded 8-K Item 2.02/Ex 99.1, 10-K Item 1A/7, and 10-Q Item 2/1A narrative sections directly from SEC filings.".to_owned(),
            requires_internet: true,
            builtin: true,
        },
        CatalogToolDescriptor {
            id: LIVE_TOOL_CALC.to_owned(),
            name: "Deterministic Calculator".to_owned(),
            category: "local".to_owned(),
            summary: "Run exact offline arithmetic, ratios, spreads, and percentage changes.".to_owned(),
            requires_internet: false,
            builtin: true,
        },
        CatalogToolDescriptor {
            id: "document_retrieve".to_owned(),
            name: "Room Document Retrieve".to_owned(),
            category: "local".to_owned(),
            summary: "Search authorized local room documents and pinned artifacts.".to_owned(),
            requires_internet: false,
            builtin: true,
        },
        CatalogToolDescriptor {
            id: "portfolio_inspect".to_owned(),
            name: "Portfolio Inspect".to_owned(),
            category: "local".to_owned(),
            summary: "Inspect imported local holdings, weights, and cap bands without leaving the machine.".to_owned(),
            requires_internet: false,
            builtin: true,
        },
    ]
}

fn default_avatar_for_bot_id(bot_id: &str) -> &'static str {
    let lower = bot_id.to_ascii_lowercase();
    if lower.contains("mara") {
        "mara"
    } else if lower.contains("atlas") {
        "atlas"
    } else if lower.contains("vigil") {
        "vigil"
    } else if lower.contains("quill") {
        "quill"
    } else if lower.contains("ledger") {
        "ledger"
    } else {
        "assistant"
    }
}

/// Thread-safe handle to the `bot_extensions.sqlite3` sidecar store.
#[derive(Clone, Debug)]
pub struct BotExtensionsStore {
    pool: SqlitePool,
}

impl BotExtensionsStore {
    /// Opens (or creates) `bot_extensions.sqlite3` inside `dir`, initializes its
    /// schema, and idempotently seeds starter skills, plugins, MCP templates,
    /// and starter bot loadouts.
    pub async fn open_in_dir(dir: &Path) -> Result<Self, String> {
        let db_path = dir.join("bot_extensions.sqlite3");
        let opts = SqliteConnectOptions::from_str(&format!("sqlite://{}", db_path.display()))
            .map_err(|e| format!("invalid extensions sqlite path: {e}"))?
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .busy_timeout(std::time::Duration::from_secs(5));
        let pool = SqlitePoolOptions::new()
            .max_connections(6)
            .connect_with(opts)
            .await
            .map_err(|e| format!("failed to open bot_extensions.sqlite3: {e}"))?;
        let store = Self { pool };
        store.init_and_seed().await?;
        Ok(store)
    }

    /// Opens an isolated in-memory extensions store (used in unit tests and ephemeral servers).
    pub async fn open_in_memory() -> Result<Self, String> {
        let opts = SqliteConnectOptions::from_str("sqlite::memory:")
            .map_err(|e| format!("invalid in-memory sqlite options: {e}"))?;
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(opts)
            .await
            .map_err(|e| format!("failed to open in-memory extensions store: {e}"))?;
        let store = Self { pool };
        store.init_and_seed().await?;
        Ok(store)
    }

    async fn init_and_seed(&self) -> Result<(), String> {
        let schema_sql = r#"
CREATE TABLE IF NOT EXISTS catalog_skills (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    category TEXT NOT NULL,
    summary TEXT NOT NULL,
    prompt_markdown TEXT NOT NULL,
    tags_json TEXT NOT NULL DEFAULT '[]',
    builtin INTEGER NOT NULL DEFAULT 0,
    enabled INTEGER NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS catalog_plugins (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    category TEXT NOT NULL,
    summary TEXT NOT NULL,
    tool_ids_json TEXT NOT NULL DEFAULT '[]',
    skill_ids_json TEXT NOT NULL DEFAULT '[]',
    mcp_ids_json TEXT NOT NULL DEFAULT '[]',
    default_domains_json TEXT NOT NULL DEFAULT '[]',
    builtin INTEGER NOT NULL DEFAULT 0,
    enabled INTEGER NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS catalog_mcps (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    category TEXT NOT NULL,
    summary TEXT NOT NULL,
    transport TEXT NOT NULL CHECK (transport IN ('http', 'stdio')),
    endpoint_or_command TEXT NOT NULL,
    args_json TEXT NOT NULL DEFAULT '[]',
    allowed_tools_json TEXT NOT NULL DEFAULT '[]',
    read_only INTEGER NOT NULL DEFAULT 1,
    allow_loopback INTEGER NOT NULL DEFAULT 1,
    timeout_ms INTEGER NOT NULL DEFAULT 10000,
    builtin INTEGER NOT NULL DEFAULT 0,
    enabled INTEGER NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS bot_loadouts (
    bot_id TEXT PRIMARY KEY,
    avatar_character TEXT NOT NULL DEFAULT 'assistant',
    attributes_json TEXT NOT NULL,
    context_window_tokens INTEGER NOT NULL DEFAULT 131072,
    internet_enabled INTEGER NOT NULL DEFAULT 0,
    egress_mode TEXT NOT NULL DEFAULT 'denylist',
    egress_domains_json TEXT NOT NULL DEFAULT '[]',
    tool_ids_json TEXT NOT NULL DEFAULT '[]',
    skill_ids_json TEXT NOT NULL DEFAULT '[]',
    plugin_ids_json TEXT NOT NULL DEFAULT '[]',
    mcp_ids_json TEXT NOT NULL DEFAULT '[]',
    heartbeat_enabled INTEGER NOT NULL DEFAULT 0,
    heartbeat_interval_seconds INTEGER NOT NULL DEFAULT 900,
    heartbeat_prompt TEXT NOT NULL DEFAULT '',
    heartbeat_suppress_noop INTEGER NOT NULL DEFAULT 1,
    heartbeat_status TEXT NOT NULL DEFAULT 'off',
    heartbeat_last_checked_at TEXT,
    heartbeat_last_fired_at TEXT,
    heartbeat_last_outcome TEXT,
    heartbeat_fire_count INTEGER NOT NULL DEFAULT 0,
    heartbeat_noop_count INTEGER NOT NULL DEFAULT 0,
    updated_at TEXT NOT NULL
);
"#;
        for stmt in schema_sql
            .split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            sqlx::query(stmt)
                .execute(&self.pool)
                .await
                .map_err(|e| format!("extensions schema error: {e}"))?;
        }
        // Idempotently add `context_window_tokens` to pre-existing sidecar databases.
        let has_context_col: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM pragma_table_info('bot_loadouts') WHERE name = 'context_window_tokens'",
        )
        .fetch_one(&self.pool)
        .await
        .map_err(|e| format!("extensions pragma check error: {e}"))?;
        if has_context_col == 0 {
            sqlx::query(
                "ALTER TABLE bot_loadouts ADD COLUMN context_window_tokens INTEGER NOT NULL DEFAULT 131072",
            )
            .execute(&self.pool)
            .await
            .map_err(|e| format!("extensions migration error: {e}"))?;
        }
        self.seed_defaults().await
    }

    async fn seed_defaults(&self) -> Result<(), String> {
        let now =
            DateTime::<Utc>::from(SystemTime::now()).to_rfc3339_opts(SecondsFormat::Secs, true);

        let starter_skills = [
            (
                "skill_macro_regime",
                "Macro Regime Brief",
                "macro",
                "Frames yields, central bank policy, inflation, and cross-asset sensitivity.",
                "When analyzing macro topics: (1) anchor to latest observed Treasury yields, policy rates, and inflation prints, (2) distinguish cyclical vs structural shifts, (3) state concrete upside/downside catalysts and invalidation levels.",
                vec!["macro", "rates", "fed"],
            ),
            (
                "skill_web_verification",
                "Live Web Verification",
                "research",
                "Prioritizes verifying current facts via live web search/fetch and citing source URLs.",
                "Whenever asked about current prices, recent news, policy changes, or verifiable external facts, run live web/data tools first, cite exact source URLs and observation dates, and call out any missing or blocked sources honestly.",
                vec!["web", "citations", "verification"],
            ),
            (
                "skill_sec_filings",
                "SEC Filings Deep Read",
                "fundamentals",
                "Examines 10-K/10-Q/8-K disclosures, revenue drivers, margins, and footnote risks.",
                "Prioritize primary SEC EDGAR filings over secondary commentary. Separate reported GAAP figures from management adjustments, highlight cash-flow conversion, and note filing dates.",
                vec!["filings", "sec", "earnings"],
            ),
            (
                "skill_risk_stress",
                "Tail-Risk & Concentration Audit",
                "risk",
                "Stress-tests single-name concentration, correlation clustering, and downside scenarios.",
                "Actively challenge consensus narratives. Quantify worst-case drawdown paths, factor overlap, and liquidity bottlenecks before endorsing any thesis.",
                vec!["risk", "drawdown", "portfolio"],
            ),
            (
                "skill_desk_synthesis",
                "Desk Synthesis & Follow-Up",
                "coordination",
                "Distills room threads into crisp takeaways, open questions, and next checks.",
                "Lead with the direct answer, summarize areas of agreement and unresolved dissent concisely, and surface only concrete high-value next steps.",
                vec!["synthesis", "summary", "desk"],
            ),
            (
                "skill_provenance_audit",
                "Provenance & Math Audit",
                "audit",
                "Verifies numerical consistency, freshness gaps, and citation hygiene.",
                "Audit calculations step-by-step using deterministic math, flag stale timestamps or conflicting numbers, and never paper over gaps in evidence.",
                vec!["audit", "math", "provenance"],
            ),
        ];

        for (id, name, category, summary, prompt_md, tags) in starter_skills {
            let tags_json = serde_json::to_string(&tags).unwrap_or_else(|_| "[]".to_owned());
            sqlx::query(
                "INSERT OR IGNORE INTO catalog_skills \
                 (id, name, category, summary, prompt_markdown, tags_json, builtin, enabled, created_at, updated_at) \
                 VALUES (?, ?, ?, ?, ?, ?, 1, 1, ?, ?)",
            )
            .bind(id)
            .bind(name)
            .bind(category)
            .bind(summary)
            .bind(prompt_md)
            .bind(tags_json)
            .bind(&now)
            .bind(&now)
            .execute(&self.pool)
            .await
            .map_err(|e| format!("failed to seed skill {id}: {e}"))?;
        }

        let starter_plugins = [
            (
                "plugin_macro_live_web",
                "Macro & Live Web Pack",
                "macro",
                "Equips live web search, page reader, FRED macro series, live market quotes, and macro/web verification skills.",
                vec![
                    LIVE_TOOL_WEB_SEARCH,
                    LIVE_TOOL_WEB_FETCH,
                    LIVE_TOOL_FRED_MACRO,
                    LIVE_TOOL_MARKET_QUOTES,
                    LIVE_TOOL_CALC,
                ],
                vec!["skill_macro_regime", "skill_web_verification"],
                Vec::<&str>::new(),
                vec![
                    "fred.stlouisfed.org",
                    "federalreserve.gov",
                    "finance.yahoo.com",
                    "reuters.com",
                ],
            ),
            (
                "plugin_sec_research",
                "SEC Filings Pack",
                "fundamentals",
                "Equips SEC EDGAR filing lookups, XBRL financials, Form 4 insider filings, filing section excerpts, HTTPS page reader, local documents, and SEC Deep Read skill.",
                vec![
                    LIVE_TOOL_SEC_EDGAR,
                    LIVE_TOOL_SEC_FINANCIALS,
                    LIVE_TOOL_SEC_INSIDERS,
                    LIVE_TOOL_SEC_FILING_SECTION,
                    LIVE_TOOL_WEB_FETCH,
                    "document_retrieve",
                ],
                vec!["skill_sec_filings"],
                Vec::<&str>::new(),
                vec!["sec.gov", "data.sec.gov", "www.sec.gov"],
            ),
            (
                "plugin_quant_desk",
                "Portfolio & Math Pack",
                "local",
                "Local-only bundle with portfolio inspection, exact calculations, and risk/provenance skills.",
                vec!["portfolio_inspect", LIVE_TOOL_CALC, "document_retrieve"],
                vec!["skill_risk_stress", "skill_provenance_audit"],
                Vec::<&str>::new(),
                Vec::<&str>::new(),
            ),
            (
                "plugin_open_web_scout",
                "Open Web Scout",
                "research",
                "Lightweight live web research bundle (web search + page reader + citation verification skill).",
                vec![LIVE_TOOL_WEB_SEARCH, LIVE_TOOL_WEB_FETCH],
                vec!["skill_web_verification"],
                Vec::<&str>::new(),
                Vec::<&str>::new(),
            ),
        ];

        for (id, name, category, summary, tools, skills, mcps, domains) in starter_plugins {
            sqlx::query(
                "INSERT OR IGNORE INTO catalog_plugins \
                 (id, name, category, summary, tool_ids_json, skill_ids_json, mcp_ids_json, default_domains_json, builtin, enabled, created_at, updated_at) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, 1, 1, ?, ?)",
            )
            .bind(id)
            .bind(name)
            .bind(category)
            .bind(summary)
            .bind(serde_json::to_string(&tools).unwrap_or_else(|_| "[]".to_owned()))
            .bind(serde_json::to_string(&skills).unwrap_or_else(|_| "[]".to_owned()))
            .bind(serde_json::to_string(&mcps).unwrap_or_else(|_| "[]".to_owned()))
            .bind(serde_json::to_string(&domains).unwrap_or_else(|_| "[]".to_owned()))
            .bind(&now)
            .bind(&now)
            .execute(&self.pool)
            .await
            .map_err(|e| format!("failed to seed plugin {id}: {e}"))?;
        }

        // Seed a helpful disabled starter MCP template showing how local HTTP MCP servers connect.
        sqlx::query(
            "INSERT OR IGNORE INTO catalog_mcps \
             (id, name, category, summary, transport, endpoint_or_command, args_json, allowed_tools_json, read_only, allow_loopback, timeout_ms, builtin, enabled, created_at, updated_at) \
             VALUES (?, ?, ?, ?, 'http', ?, '[]', '[]', 1, 1, 10000, 1, 0, ?, ?)",
        )
        .bind("mcp_local_template")
        .bind("Local HTTP MCP Template")
        .bind("mcp")
        .bind("Example local read-only JSON-RPC MCP connector (edit endpoint & enable when running a local MCP server).")
        .bind("http://127.0.0.1:8787/mcp")
        .bind(&now)
        .bind(&now)
        .execute(&self.pool)
        .await
        .map_err(|e| format!("failed to seed starter mcp template: {e}"))?;

        // Seed starter bot loadouts (INSERT OR IGNORE so user customizations persist across restarts!).
        let starter_loadouts = vec![
            BotLoadoutRecord {
                bot_id: "bot_general_assistant".to_owned(),
                avatar_character: "assistant".to_owned(),
                attributes: BotAttributes {
                    rigor: 72,
                    depth: 62,
                    skepticism: 50,
                    tool_initiative: 58,
                },
                context_window_tokens: DEFAULT_CONTEXT_WINDOW_TOKENS,
                internet_enabled: false,
                egress_mode: EgressMode::Denylist,
                egress_domains: Vec::new(),
                tool_ids: vec!["document_retrieve".to_owned(), LIVE_TOOL_CALC.to_owned()],
                skill_ids: vec!["skill_desk_synthesis".to_owned()],
                plugin_ids: Vec::new(),
                mcp_ids: Vec::new(),
                heartbeat: BotHeartbeatConfig {
                    enabled: true,
                    interval_seconds: DEFAULT_HEARTBEAT_INTERVAL_SECONDS,
                    prompt: "Review recent room messages for unanswered questions, unresolved follow-ups, or useful synthesis. Only speak up if you can add concrete value; otherwise stay quiet and do not invent work.".to_owned(),
                    suppress_noop: true,
                    status: "active".to_owned(),
                    last_checked_at: None,
                    last_fired_at: Some(now.clone()),
                    last_outcome: Some("armed".to_owned()),
                    fire_count: 0,
                    noop_count: 0,
                },
                updated_at: now.clone(),
            },
            BotLoadoutRecord {
                bot_id: "bot_mara".to_owned(),
                avatar_character: "mara".to_owned(),
                attributes: BotAttributes {
                    rigor: 78,
                    depth: 82,
                    skepticism: 72,
                    tool_initiative: 88,
                },
                context_window_tokens: DEFAULT_CONTEXT_WINDOW_TOKENS,
                internet_enabled: true,
                egress_mode: EgressMode::Denylist,
                egress_domains: Vec::new(),
                tool_ids: vec![
                    LIVE_TOOL_WEB_SEARCH.to_owned(),
                    LIVE_TOOL_WEB_FETCH.to_owned(),
                    LIVE_TOOL_FRED_MACRO.to_owned(),
                    LIVE_TOOL_MARKET_QUOTES.to_owned(),
                    LIVE_TOOL_CALC.to_owned(),
                ],
                skill_ids: vec![
                    "skill_macro_regime".to_owned(),
                    "skill_web_verification".to_owned(),
                ],
                plugin_ids: vec!["plugin_macro_live_web".to_owned()],
                mcp_ids: Vec::new(),
                heartbeat: BotHeartbeatConfig::default(),
                updated_at: now.clone(),
            },
            BotLoadoutRecord {
                bot_id: "bot_atlas".to_owned(),
                avatar_character: "atlas".to_owned(),
                attributes: BotAttributes {
                    rigor: 82,
                    depth: 86,
                    skepticism: 66,
                    tool_initiative: 60,
                },
                context_window_tokens: DEFAULT_CONTEXT_WINDOW_TOKENS,
                internet_enabled: false,
                egress_mode: EgressMode::Denylist,
                egress_domains: Vec::new(),
                tool_ids: vec![
                    "portfolio_inspect".to_owned(),
                    "document_retrieve".to_owned(),
                    LIVE_TOOL_CALC.to_owned(),
                ],
                skill_ids: vec!["skill_desk_synthesis".to_owned()],
                plugin_ids: Vec::new(),
                mcp_ids: Vec::new(),
                heartbeat: BotHeartbeatConfig::default(),
                updated_at: now.clone(),
            },
            BotLoadoutRecord {
                bot_id: "bot_vigil".to_owned(),
                avatar_character: "vigil".to_owned(),
                attributes: BotAttributes {
                    rigor: 90,
                    depth: 76,
                    skepticism: 95,
                    tool_initiative: 68,
                },
                context_window_tokens: DEFAULT_CONTEXT_WINDOW_TOKENS,
                internet_enabled: false,
                egress_mode: EgressMode::Denylist,
                egress_domains: Vec::new(),
                tool_ids: vec!["portfolio_inspect".to_owned(), LIVE_TOOL_CALC.to_owned()],
                skill_ids: vec!["skill_risk_stress".to_owned()],
                plugin_ids: vec!["plugin_quant_desk".to_owned()],
                mcp_ids: Vec::new(),
                heartbeat: BotHeartbeatConfig::default(),
                updated_at: now.clone(),
            },
            BotLoadoutRecord {
                bot_id: "bot_quill".to_owned(),
                avatar_character: "quill".to_owned(),
                attributes: BotAttributes {
                    rigor: 92,
                    depth: 85,
                    skepticism: 78,
                    tool_initiative: 82,
                },
                context_window_tokens: DEFAULT_CONTEXT_WINDOW_TOKENS,
                internet_enabled: true,
                egress_mode: EgressMode::Allowlist,
                egress_domains: vec![
                    "sec.gov".to_owned(),
                    "data.sec.gov".to_owned(),
                    "www.sec.gov".to_owned(),
                ],
                tool_ids: vec![
                    LIVE_TOOL_SEC_EDGAR.to_owned(),
                    LIVE_TOOL_SEC_FINANCIALS.to_owned(),
                    LIVE_TOOL_SEC_INSIDERS.to_owned(),
                    LIVE_TOOL_SEC_FILING_SECTION.to_owned(),
                    LIVE_TOOL_WEB_FETCH.to_owned(),
                    "document_retrieve".to_owned(),
                ],
                skill_ids: vec!["skill_sec_filings".to_owned()],
                plugin_ids: vec!["plugin_sec_research".to_owned()],
                mcp_ids: Vec::new(),
                heartbeat: BotHeartbeatConfig::default(),
                updated_at: now.clone(),
            },
            BotLoadoutRecord {
                bot_id: "bot_ledger".to_owned(),
                avatar_character: "ledger".to_owned(),
                attributes: BotAttributes {
                    rigor: 96,
                    depth: 72,
                    skepticism: 88,
                    tool_initiative: 65,
                },
                context_window_tokens: DEFAULT_CONTEXT_WINDOW_TOKENS,
                internet_enabled: false,
                egress_mode: EgressMode::Denylist,
                egress_domains: Vec::new(),
                tool_ids: vec![
                    "document_retrieve".to_owned(),
                    LIVE_TOOL_CALC.to_owned(),
                    "portfolio_inspect".to_owned(),
                ],
                skill_ids: vec!["skill_provenance_audit".to_owned()],
                plugin_ids: Vec::new(),
                mcp_ids: Vec::new(),
                heartbeat: BotHeartbeatConfig::default(),
                updated_at: now,
            },
        ];

        for loadout in starter_loadouts {
            self.insert_loadout_if_missing(&loadout).await?;
        }
        Ok(())
    }

    async fn insert_loadout_if_missing(&self, loadout: &BotLoadoutRecord) -> Result<(), String> {
        let clamped_context = clamp_context_window_tokens(loadout.context_window_tokens);
        sqlx::query(
            "INSERT OR IGNORE INTO bot_loadouts ( \
                bot_id, avatar_character, attributes_json, context_window_tokens, internet_enabled, egress_mode, \
                egress_domains_json, tool_ids_json, skill_ids_json, plugin_ids_json, mcp_ids_json, \
                heartbeat_enabled, heartbeat_interval_seconds, heartbeat_prompt, \
                heartbeat_suppress_noop, heartbeat_status, heartbeat_last_checked_at, \
                heartbeat_last_fired_at, heartbeat_last_outcome, heartbeat_fire_count, \
                heartbeat_noop_count, updated_at \
             ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&loadout.bot_id)
        .bind(&loadout.avatar_character)
        .bind(
            serde_json::to_string(&loadout.attributes.clamped())
                .unwrap_or_else(|_| "{}".to_owned()),
        )
        .bind(i64::try_from(clamped_context).unwrap_or(131_072))
        .bind(i64::from(loadout.internet_enabled))
        .bind(loadout.egress_mode.as_str())
        .bind(serde_json::to_string(&loadout.egress_domains).unwrap_or_else(|_| "[]".to_owned()))
        .bind(serde_json::to_string(&loadout.tool_ids).unwrap_or_else(|_| "[]".to_owned()))
        .bind(serde_json::to_string(&loadout.skill_ids).unwrap_or_else(|_| "[]".to_owned()))
        .bind(serde_json::to_string(&loadout.plugin_ids).unwrap_or_else(|_| "[]".to_owned()))
        .bind(serde_json::to_string(&loadout.mcp_ids).unwrap_or_else(|_| "[]".to_owned()))
        .bind(i64::from(loadout.heartbeat.enabled))
        .bind(i64::try_from(loadout.heartbeat.interval_seconds).unwrap_or(900))
        .bind(&loadout.heartbeat.prompt)
        .bind(i64::from(loadout.heartbeat.suppress_noop))
        .bind(&loadout.heartbeat.status)
        .bind(&loadout.heartbeat.last_checked_at)
        .bind(&loadout.heartbeat.last_fired_at)
        .bind(&loadout.heartbeat.last_outcome)
        .bind(i64::try_from(loadout.heartbeat.fire_count).unwrap_or(0))
        .bind(i64::try_from(loadout.heartbeat.noop_count).unwrap_or(0))
        .bind(&loadout.updated_at)
        .execute(&self.pool)
        .await
        .map_err(|e| format!("failed to seed loadout for {}: {e}", loadout.bot_id))?;
        Ok(())
    }

    pub async fn get_catalog(&self) -> Result<ExtensionsCatalogSnapshot, String> {
        let skills = self.list_skills().await?;
        let plugins = self.list_plugins().await?;
        let mcps = self.list_mcps().await?;
        Ok(ExtensionsCatalogSnapshot {
            tools: builtin_tool_descriptors(),
            skills,
            plugins,
            mcps,
        })
    }

    pub async fn list_skills(&self) -> Result<Vec<CatalogSkillRecord>, String> {
        let rows = sqlx::query(
            "SELECT id, name, category, summary, prompt_markdown, tags_json, builtin, enabled, created_at, updated_at \
             FROM catalog_skills ORDER BY builtin DESC, name ASC",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| format!("failed to list skills: {e}"))?;
        Ok(rows.into_iter().map(row_to_skill).collect())
    }

    pub async fn upsert_skill(
        &self,
        record: &CatalogSkillRecord,
    ) -> Result<CatalogSkillRecord, String> {
        sqlx::query(
            "INSERT INTO catalog_skills \
             (id, name, category, summary, prompt_markdown, tags_json, builtin, enabled, created_at, updated_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT(id) DO UPDATE SET \
               name = excluded.name, \
               category = excluded.category, \
               summary = excluded.summary, \
               prompt_markdown = excluded.prompt_markdown, \
               tags_json = excluded.tags_json, \
               enabled = excluded.enabled, \
               updated_at = excluded.updated_at",
        )
        .bind(&record.id)
        .bind(&record.name)
        .bind(&record.category)
        .bind(&record.summary)
        .bind(&record.prompt_markdown)
        .bind(serde_json::to_string(&record.tags).unwrap_or_else(|_| "[]".to_owned()))
        .bind(i64::from(record.builtin))
        .bind(i64::from(record.enabled))
        .bind(&record.created_at)
        .bind(&record.updated_at)
        .execute(&self.pool)
        .await
        .map_err(|e| format!("failed to upsert skill: {e}"))?;
        self.get_skill(&record.id)
            .await?
            .ok_or_else(|| "skill missing after upsert".to_owned())
    }

    pub async fn get_skill(&self, id: &str) -> Result<Option<CatalogSkillRecord>, String> {
        let row = sqlx::query(
            "SELECT id, name, category, summary, prompt_markdown, tags_json, builtin, enabled, created_at, updated_at \
             FROM catalog_skills WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| format!("failed to read skill: {e}"))?;
        Ok(row.map(row_to_skill))
    }

    pub async fn delete_skill(&self, id: &str) -> Result<bool, String> {
        let res = sqlx::query("DELETE FROM catalog_skills WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(|e| format!("failed to delete skill: {e}"))?;
        Ok(res.rows_affected() > 0)
    }

    pub async fn list_plugins(&self) -> Result<Vec<CatalogPluginRecord>, String> {
        let rows = sqlx::query(
            "SELECT id, name, category, summary, tool_ids_json, skill_ids_json, mcp_ids_json, default_domains_json, builtin, enabled, created_at, updated_at \
             FROM catalog_plugins ORDER BY builtin DESC, name ASC",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| format!("failed to list plugins: {e}"))?;
        Ok(rows.into_iter().map(row_to_plugin).collect())
    }

    pub async fn get_plugin(&self, id: &str) -> Result<Option<CatalogPluginRecord>, String> {
        let row = sqlx::query(
            "SELECT id, name, category, summary, tool_ids_json, skill_ids_json, mcp_ids_json, default_domains_json, builtin, enabled, created_at, updated_at \
             FROM catalog_plugins WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| format!("failed to read plugin: {e}"))?;
        Ok(row.map(row_to_plugin))
    }

    pub async fn upsert_plugin(
        &self,
        record: &CatalogPluginRecord,
    ) -> Result<CatalogPluginRecord, String> {
        sqlx::query(
            "INSERT INTO catalog_plugins \
             (id, name, category, summary, tool_ids_json, skill_ids_json, mcp_ids_json, default_domains_json, builtin, enabled, created_at, updated_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT(id) DO UPDATE SET \
               name = excluded.name, \
               category = excluded.category, \
               summary = excluded.summary, \
               tool_ids_json = excluded.tool_ids_json, \
               skill_ids_json = excluded.skill_ids_json, \
               mcp_ids_json = excluded.mcp_ids_json, \
               default_domains_json = excluded.default_domains_json, \
               enabled = excluded.enabled, \
               updated_at = excluded.updated_at",
        )
        .bind(&record.id)
        .bind(&record.name)
        .bind(&record.category)
        .bind(&record.summary)
        .bind(serde_json::to_string(&record.tool_ids).unwrap_or_else(|_| "[]".to_owned()))
        .bind(serde_json::to_string(&record.skill_ids).unwrap_or_else(|_| "[]".to_owned()))
        .bind(serde_json::to_string(&record.mcp_ids).unwrap_or_else(|_| "[]".to_owned()))
        .bind(serde_json::to_string(&record.default_domains).unwrap_or_else(|_| "[]".to_owned()))
        .bind(i64::from(record.builtin))
        .bind(i64::from(record.enabled))
        .bind(&record.created_at)
        .bind(&record.updated_at)
        .execute(&self.pool)
        .await
        .map_err(|e| format!("failed to upsert plugin: {e}"))?;
        self.get_plugin(&record.id)
            .await?
            .ok_or_else(|| "plugin missing after upsert".to_owned())
    }

    pub async fn delete_plugin(&self, id: &str) -> Result<bool, String> {
        let res = sqlx::query("DELETE FROM catalog_plugins WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(|e| format!("failed to delete plugin: {e}"))?;
        Ok(res.rows_affected() > 0)
    }

    pub async fn list_mcps(&self) -> Result<Vec<CatalogMcpRecord>, String> {
        let rows = sqlx::query(
            "SELECT id, name, category, summary, transport, endpoint_or_command, args_json, allowed_tools_json, read_only, allow_loopback, timeout_ms, builtin, enabled, created_at, updated_at \
             FROM catalog_mcps ORDER BY builtin DESC, name ASC",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| format!("failed to list mcps: {e}"))?;
        Ok(rows.into_iter().map(row_to_mcp).collect())
    }

    pub async fn get_mcp(&self, id: &str) -> Result<Option<CatalogMcpRecord>, String> {
        let row = sqlx::query(
            "SELECT id, name, category, summary, transport, endpoint_or_command, args_json, allowed_tools_json, read_only, allow_loopback, timeout_ms, builtin, enabled, created_at, updated_at \
             FROM catalog_mcps WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| format!("failed to read mcp: {e}"))?;
        Ok(row.map(row_to_mcp))
    }

    pub async fn upsert_mcp(&self, record: &CatalogMcpRecord) -> Result<CatalogMcpRecord, String> {
        sqlx::query(
            "INSERT INTO catalog_mcps \
             (id, name, category, summary, transport, endpoint_or_command, args_json, allowed_tools_json, read_only, allow_loopback, timeout_ms, builtin, enabled, created_at, updated_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT(id) DO UPDATE SET \
               name = excluded.name, \
               category = excluded.category, \
               summary = excluded.summary, \
               transport = excluded.transport, \
               endpoint_or_command = excluded.endpoint_or_command, \
               args_json = excluded.args_json, \
               allowed_tools_json = excluded.allowed_tools_json, \
               read_only = excluded.read_only, \
               allow_loopback = excluded.allow_loopback, \
               timeout_ms = excluded.timeout_ms, \
               enabled = excluded.enabled, \
               updated_at = excluded.updated_at",
        )
        .bind(&record.id)
        .bind(&record.name)
        .bind(&record.category)
        .bind(&record.summary)
        .bind(record.transport.as_str())
        .bind(&record.endpoint_or_command)
        .bind(serde_json::to_string(&record.args).unwrap_or_else(|_| "[]".to_owned()))
        .bind(serde_json::to_string(&record.allowed_tools).unwrap_or_else(|_| "[]".to_owned()))
        .bind(i64::from(record.read_only))
        .bind(i64::from(record.allow_loopback))
        .bind(i64::try_from(record.timeout_ms.clamp(MIN_MCP_TIMEOUT_MS, MAX_MCP_TIMEOUT_MS)).unwrap_or(10_000))
        .bind(i64::from(record.builtin))
        .bind(i64::from(record.enabled))
        .bind(&record.created_at)
        .bind(&record.updated_at)
        .execute(&self.pool)
        .await
        .map_err(|e| format!("failed to upsert mcp: {e}"))?;
        self.get_mcp(&record.id)
            .await?
            .ok_or_else(|| "mcp missing after upsert".to_owned())
    }

    pub async fn delete_mcp(&self, id: &str) -> Result<bool, String> {
        let res = sqlx::query("DELETE FROM catalog_mcps WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(|e| format!("failed to delete mcp: {e}"))?;
        Ok(res.rows_affected() > 0)
    }

    pub async fn list_bot_loadouts(&self) -> Result<Vec<BotLoadoutRecord>, String> {
        let rows = sqlx::query(
            "SELECT bot_id, avatar_character, attributes_json, context_window_tokens, internet_enabled, egress_mode, \
                    egress_domains_json, tool_ids_json, skill_ids_json, plugin_ids_json, mcp_ids_json, \
                    heartbeat_enabled, heartbeat_interval_seconds, heartbeat_prompt, \
                    heartbeat_suppress_noop, heartbeat_status, heartbeat_last_checked_at, \
                    heartbeat_last_fired_at, heartbeat_last_outcome, heartbeat_fire_count, \
                    heartbeat_noop_count, updated_at \
             FROM bot_loadouts ORDER BY bot_id ASC",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| format!("failed to list bot loadouts: {e}"))?;
        Ok(rows.into_iter().map(row_to_loadout).collect())
    }

    pub async fn get_bot_loadout(&self, bot_id: &str) -> Result<BotLoadoutRecord, String> {
        let row = sqlx::query(
            "SELECT bot_id, avatar_character, attributes_json, context_window_tokens, internet_enabled, egress_mode, \
                    egress_domains_json, tool_ids_json, skill_ids_json, plugin_ids_json, mcp_ids_json, \
                    heartbeat_enabled, heartbeat_interval_seconds, heartbeat_prompt, \
                    heartbeat_suppress_noop, heartbeat_status, heartbeat_last_checked_at, \
                    heartbeat_last_fired_at, heartbeat_last_outcome, heartbeat_fire_count, \
                    heartbeat_noop_count, updated_at \
             FROM bot_loadouts WHERE bot_id = ?",
        )
        .bind(bot_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| format!("failed to read bot loadout: {e}"))?;
        match row {
            Some(r) => Ok(row_to_loadout(r)),
            None => {
                let now = DateTime::<Utc>::from(SystemTime::now())
                    .to_rfc3339_opts(SecondsFormat::Secs, true);
                Ok(BotLoadoutRecord::default_for_bot(bot_id, &now))
            }
        }
    }

    pub async fn upsert_bot_loadout(
        &self,
        loadout: &BotLoadoutRecord,
    ) -> Result<BotLoadoutRecord, String> {
        let normalized_domains = normalize_domain_list(loadout.egress_domains.iter().cloned());
        let clamped_context = clamp_context_window_tokens(loadout.context_window_tokens);
        let clamped_interval = loadout.heartbeat.interval_seconds.clamp(
            MIN_HEARTBEAT_INTERVAL_SECONDS,
            MAX_HEARTBEAT_INTERVAL_SECONDS,
        );
        let hb_status = if !loadout.heartbeat.enabled {
            "off"
        } else if loadout.heartbeat.status == "paused" {
            "paused"
        } else {
            "active"
        };

        sqlx::query(
            "INSERT INTO bot_loadouts ( \
                bot_id, avatar_character, attributes_json, context_window_tokens, internet_enabled, egress_mode, \
                egress_domains_json, tool_ids_json, skill_ids_json, plugin_ids_json, mcp_ids_json, \
                heartbeat_enabled, heartbeat_interval_seconds, heartbeat_prompt, \
                heartbeat_suppress_noop, heartbeat_status, heartbeat_last_checked_at, \
                heartbeat_last_fired_at, heartbeat_last_outcome, heartbeat_fire_count, \
                heartbeat_noop_count, updated_at \
             ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT(bot_id) DO UPDATE SET \
                avatar_character = excluded.avatar_character, \
                attributes_json = excluded.attributes_json, \
                context_window_tokens = excluded.context_window_tokens, \
                internet_enabled = excluded.internet_enabled, \
                egress_mode = excluded.egress_mode, \
                egress_domains_json = excluded.egress_domains_json, \
                tool_ids_json = excluded.tool_ids_json, \
                skill_ids_json = excluded.skill_ids_json, \
                plugin_ids_json = excluded.plugin_ids_json, \
                mcp_ids_json = excluded.mcp_ids_json, \
                heartbeat_enabled = excluded.heartbeat_enabled, \
                heartbeat_interval_seconds = excluded.heartbeat_interval_seconds, \
                heartbeat_prompt = excluded.heartbeat_prompt, \
                heartbeat_suppress_noop = excluded.heartbeat_suppress_noop, \
                heartbeat_status = excluded.heartbeat_status, \
                heartbeat_last_checked_at = excluded.heartbeat_last_checked_at, \
                heartbeat_last_fired_at = excluded.heartbeat_last_fired_at, \
                heartbeat_last_outcome = excluded.heartbeat_last_outcome, \
                heartbeat_fire_count = excluded.heartbeat_fire_count, \
                heartbeat_noop_count = excluded.heartbeat_noop_count, \
                updated_at = excluded.updated_at",
        )
        .bind(&loadout.bot_id)
        .bind(&loadout.avatar_character)
        .bind(
            serde_json::to_string(&loadout.attributes.clamped())
                .unwrap_or_else(|_| "{}".to_owned()),
        )
        .bind(i64::try_from(clamped_context).unwrap_or(131_072))
        .bind(i64::from(loadout.internet_enabled))
        .bind(loadout.egress_mode.as_str())
        .bind(serde_json::to_string(&normalized_domains).unwrap_or_else(|_| "[]".to_owned()))
        .bind(serde_json::to_string(&loadout.tool_ids).unwrap_or_else(|_| "[]".to_owned()))
        .bind(serde_json::to_string(&loadout.skill_ids).unwrap_or_else(|_| "[]".to_owned()))
        .bind(serde_json::to_string(&loadout.plugin_ids).unwrap_or_else(|_| "[]".to_owned()))
        .bind(serde_json::to_string(&loadout.mcp_ids).unwrap_or_else(|_| "[]".to_owned()))
        .bind(i64::from(loadout.heartbeat.enabled))
        .bind(i64::try_from(clamped_interval).unwrap_or(900))
        .bind(&loadout.heartbeat.prompt)
        .bind(i64::from(loadout.heartbeat.suppress_noop))
        .bind(hb_status)
        .bind(&loadout.heartbeat.last_checked_at)
        .bind(&loadout.heartbeat.last_fired_at)
        .bind(&loadout.heartbeat.last_outcome)
        .bind(i64::try_from(loadout.heartbeat.fire_count).unwrap_or(0))
        .bind(i64::try_from(loadout.heartbeat.noop_count).unwrap_or(0))
        .bind(&loadout.updated_at)
        .execute(&self.pool)
        .await
        .map_err(|e| format!("failed to upsert bot loadout: {e}"))?;

        self.get_bot_loadout(&loadout.bot_id).await
    }

    /// Atomically updates only heartbeat runtime telemetry columns without
    /// touching user-editable loadout fields (attributes, egress, tools, skills,
    /// heartbeat config), preventing concurrent `PUT /loadout` clobbering.
    pub async fn record_heartbeat_tick(
        &self,
        bot_id: &str,
        checked_at: &str,
        fired_at: Option<&str>,
        outcome: &str,
        increment_fire: bool,
        increment_noop: bool,
    ) -> Result<(), String> {
        let default_row = BotLoadoutRecord::default_for_bot(bot_id, checked_at);
        let _ = sqlx::query(
            "INSERT OR IGNORE INTO bot_loadouts (
                bot_id, avatar_character, attributes_json, internet_enabled, egress_mode,
                egress_domains_json, tool_ids_json, skill_ids_json, plugin_ids_json, mcp_ids_json,
                heartbeat_enabled, heartbeat_interval_seconds, heartbeat_prompt,
                heartbeat_suppress_noop, heartbeat_status, heartbeat_last_checked_at,
                heartbeat_last_fired_at, heartbeat_last_outcome, heartbeat_fire_count,
                heartbeat_noop_count, updated_at
             ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, NULL, NULL, NULL, 0, 0, ?)",
        )
        .bind(&default_row.bot_id)
        .bind(&default_row.avatar_character)
        .bind(
            serde_json::to_string(&default_row.attributes.clamped())
                .unwrap_or_else(|_| "{}".to_owned()),
        )
        .bind(i64::from(default_row.internet_enabled))
        .bind(default_row.egress_mode.as_str())
        .bind("[]")
        .bind(serde_json::to_string(&default_row.tool_ids).unwrap_or_else(|_| "[]".to_owned()))
        .bind("[]")
        .bind("[]")
        .bind("[]")
        .bind(i64::from(default_row.heartbeat.enabled))
        .bind(i64::try_from(default_row.heartbeat.interval_seconds).unwrap_or(900))
        .bind(&default_row.heartbeat.prompt)
        .bind(i64::from(default_row.heartbeat.suppress_noop))
        .bind(&default_row.heartbeat.status)
        .bind(checked_at)
        .execute(&self.pool)
        .await
        .map_err(|e| format!("failed to ensure bot loadout row for heartbeat: {e}"))?;

        let clipped_outcome: String = outcome.chars().take(240).collect();
        let fire_delta: i64 = if increment_fire { 1 } else { 0 };
        let noop_delta: i64 = if increment_noop { 1 } else { 0 };
        sqlx::query(
            "UPDATE bot_loadouts SET
                heartbeat_last_checked_at = ?,
                heartbeat_last_fired_at = COALESCE(?, heartbeat_last_fired_at),
                heartbeat_last_outcome = ?,
                heartbeat_fire_count = heartbeat_fire_count + ?,
                heartbeat_noop_count = heartbeat_noop_count + ?,
                updated_at = ?
             WHERE bot_id = ?",
        )
        .bind(checked_at)
        .bind(fired_at)
        .bind(&clipped_outcome)
        .bind(fire_delta)
        .bind(noop_delta)
        .bind(checked_at)
        .bind(bot_id)
        .execute(&self.pool)
        .await
        .map_err(|e| format!("failed to update heartbeat telemetry: {e}"))?;
        Ok(())
    }

    /// Resolves a bot's effective tools, skills, MCPs, and egress policy by
    /// expanding any equipped enabled plugins.
    pub async fn resolve_bot_loadout(&self, bot_id: &str) -> Result<ResolvedBotLoadout, String> {
        let loadout = self.get_bot_loadout(bot_id).await?;
        let skills = self.list_skills().await?;
        let plugins = self.list_plugins().await?;
        let mcps = self.list_mcps().await?;

        let mut effective_tool_ids: BTreeSet<String> = loadout.tool_ids.iter().cloned().collect();
        let mut effective_skill_ids: BTreeSet<String> = loadout.skill_ids.iter().cloned().collect();
        let mut effective_mcp_ids: BTreeSet<String> = loadout.mcp_ids.iter().cloned().collect();

        for plugin in &plugins {
            if plugin.enabled && loadout.plugin_ids.iter().any(|id| id == &plugin.id) {
                for t in &plugin.tool_ids {
                    effective_tool_ids.insert(t.clone());
                }
                for s in &plugin.skill_ids {
                    effective_skill_ids.insert(s.clone());
                }
                for m in &plugin.mcp_ids {
                    effective_mcp_ids.insert(m.clone());
                }
            }
        }

        let effective_skills = skills
            .into_iter()
            .filter(|s| s.enabled && effective_skill_ids.contains(&s.id))
            .collect();
        let effective_mcps = mcps
            .into_iter()
            .filter(|m| m.enabled && effective_mcp_ids.contains(&m.id))
            .collect();
        let effective_egress_policy = loadout.egress_policy();

        Ok(ResolvedBotLoadout {
            loadout,
            effective_tool_ids,
            effective_skills,
            effective_mcps,
            effective_egress_policy,
        })
    }
}

fn parse_string_vec(raw: &str) -> Vec<String> {
    serde_json::from_str::<Vec<String>>(raw).unwrap_or_default()
}

fn row_to_skill(row: sqlx::sqlite::SqliteRow) -> CatalogSkillRecord {
    CatalogSkillRecord {
        id: row.get("id"),
        name: row.get("name"),
        category: row.get("category"),
        summary: row.get("summary"),
        prompt_markdown: row.get("prompt_markdown"),
        tags: parse_string_vec(&row.get::<String, _>("tags_json")),
        builtin: row.get::<i64, _>("builtin") != 0,
        enabled: row.get::<i64, _>("enabled") != 0,
        created_at: row.get("created_at"),
        updated_at: row.get("updated_at"),
    }
}

fn row_to_plugin(row: sqlx::sqlite::SqliteRow) -> CatalogPluginRecord {
    CatalogPluginRecord {
        id: row.get("id"),
        name: row.get("name"),
        category: row.get("category"),
        summary: row.get("summary"),
        tool_ids: parse_string_vec(&row.get::<String, _>("tool_ids_json")),
        skill_ids: parse_string_vec(&row.get::<String, _>("skill_ids_json")),
        mcp_ids: parse_string_vec(&row.get::<String, _>("mcp_ids_json")),
        default_domains: parse_string_vec(&row.get::<String, _>("default_domains_json")),
        builtin: row.get::<i64, _>("builtin") != 0,
        enabled: row.get::<i64, _>("enabled") != 0,
        created_at: row.get("created_at"),
        updated_at: row.get("updated_at"),
    }
}

fn row_to_mcp(row: sqlx::sqlite::SqliteRow) -> CatalogMcpRecord {
    let transport_raw: String = row.get("transport");
    CatalogMcpRecord {
        id: row.get("id"),
        name: row.get("name"),
        category: row.get("category"),
        summary: row.get("summary"),
        transport: McpTransport::parse(&transport_raw).unwrap_or(McpTransport::Http),
        endpoint_or_command: row.get("endpoint_or_command"),
        args: parse_string_vec(&row.get::<String, _>("args_json")),
        allowed_tools: parse_string_vec(&row.get::<String, _>("allowed_tools_json")),
        read_only: row.get::<i64, _>("read_only") != 0,
        allow_loopback: row.get::<i64, _>("allow_loopback") != 0,
        timeout_ms: u64::try_from(row.get::<i64, _>("timeout_ms")).unwrap_or(10_000),
        builtin: row.get::<i64, _>("builtin") != 0,
        enabled: row.get::<i64, _>("enabled") != 0,
        created_at: row.get("created_at"),
        updated_at: row.get("updated_at"),
    }
}

fn row_to_loadout(row: sqlx::sqlite::SqliteRow) -> BotLoadoutRecord {
    let attrs_raw: String = row.get("attributes_json");
    let attributes = serde_json::from_str::<BotAttributes>(&attrs_raw)
        .unwrap_or_default()
        .clamped();
    let context_window_tokens = clamp_context_window_tokens(
        u64::try_from(row.get::<i64, _>("context_window_tokens"))
            .unwrap_or(DEFAULT_CONTEXT_WINDOW_TOKENS),
    );
    let egress_mode_raw: String = row.get("egress_mode");
    BotLoadoutRecord {
        bot_id: row.get("bot_id"),
        avatar_character: row.get("avatar_character"),
        attributes,
        context_window_tokens,
        internet_enabled: row.get::<i64, _>("internet_enabled") != 0,
        egress_mode: EgressMode::parse(&egress_mode_raw).unwrap_or(EgressMode::Denylist),
        egress_domains: parse_string_vec(&row.get::<String, _>("egress_domains_json")),
        tool_ids: parse_string_vec(&row.get::<String, _>("tool_ids_json")),
        skill_ids: parse_string_vec(&row.get::<String, _>("skill_ids_json")),
        plugin_ids: parse_string_vec(&row.get::<String, _>("plugin_ids_json")),
        mcp_ids: parse_string_vec(&row.get::<String, _>("mcp_ids_json")),
        heartbeat: BotHeartbeatConfig {
            enabled: row.get::<i64, _>("heartbeat_enabled") != 0,
            interval_seconds: u64::try_from(row.get::<i64, _>("heartbeat_interval_seconds"))
                .unwrap_or(DEFAULT_HEARTBEAT_INTERVAL_SECONDS),
            prompt: row.get("heartbeat_prompt"),
            suppress_noop: row.get::<i64, _>("heartbeat_suppress_noop") != 0,
            status: row.get("heartbeat_status"),
            last_checked_at: row.get("heartbeat_last_checked_at"),
            last_fired_at: row.get("heartbeat_last_fired_at"),
            last_outcome: row.get("heartbeat_last_outcome"),
            fire_count: u64::try_from(row.get::<i64, _>("heartbeat_fire_count")).unwrap_or(0),
            noop_count: u64::try_from(row.get::<i64, _>("heartbeat_noop_count")).unwrap_or(0),
        },
        updated_at: row.get("updated_at"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn starter_seeding_enables_mara_internet_and_general_assistant_heartbeat() {
        let store = BotExtensionsStore::open_in_memory().await.expect("open");
        let catalog = store.get_catalog().await.expect("catalog");
        assert!(catalog.tools.len() >= 6);
        assert!(
            catalog
                .tools
                .iter()
                .any(|t| t.id == LIVE_TOOL_QUANT_METRICS && t.requires_internet)
        );
        assert!(
            catalog
                .tools
                .iter()
                .any(|t| t.id == LIVE_TOOL_COMPARE_TICKERS && t.requires_internet)
        );
        assert!(catalog.skills.len() >= 6);
        assert!(catalog.plugins.len() >= 4);

        let mara = store.resolve_bot_loadout("bot_mara").await.expect("mara");
        assert!(mara.loadout.internet_enabled);
        assert!(mara.effective_tool_ids.contains(LIVE_TOOL_WEB_SEARCH));
        assert!(mara.effective_tool_ids.contains(LIVE_TOOL_FRED_MACRO));
        assert!(!mara.effective_skills.is_empty());

        let assistant = store
            .resolve_bot_loadout("bot_general_assistant")
            .await
            .expect("general assistant");
        assert!(!assistant.loadout.internet_enabled);
        assert!(assistant.loadout.heartbeat.enabled);
        assert_eq!(assistant.loadout.heartbeat.status, "active");
        assert!(assistant.loadout.heartbeat.interval_seconds >= MIN_HEARTBEAT_INTERVAL_SECONDS);

        let quill = store.resolve_bot_loadout("bot_quill").await.expect("quill");
        assert!(quill.loadout.internet_enabled);
        assert_eq!(quill.loadout.egress_mode, EgressMode::Allowlist);
        assert!(quill.loadout.egress_domains.contains(&"sec.gov".to_owned()));
    }

    #[tokio::test]
    async fn record_heartbeat_tick_preserves_concurrent_user_loadout_edits() {
        let store = BotExtensionsStore::open_in_memory().await.expect("open");
        let mut mara = store.get_bot_loadout("bot_mara").await.expect("mara");
        mara.egress_mode = EgressMode::Allowlist;
        mara.egress_domains = vec!["fred.stlouisfed.org".to_owned()];
        mara.attributes.rigor = 99;
        store.upsert_bot_loadout(&mara).await.expect("upsert");

        store
            .record_heartbeat_tick(
                "bot_mara",
                "2026-12-27T11:00:00Z",
                Some("2026-12-27T11:00:00Z"),
                "noop: calm",
                false,
                true,
            )
            .await
            .expect("record tick");

        let reloaded = store.get_bot_loadout("bot_mara").await.expect("reload");
        assert_eq!(reloaded.egress_mode, EgressMode::Allowlist);
        assert_eq!(
            reloaded.egress_domains,
            vec!["fred.stlouisfed.org".to_owned()]
        );
        assert_eq!(reloaded.attributes.rigor, 99);
        assert_eq!(reloaded.heartbeat.noop_count, 1);
        assert_eq!(
            reloaded.heartbeat.last_outcome.as_deref(),
            Some("noop: calm")
        );
    }
}
