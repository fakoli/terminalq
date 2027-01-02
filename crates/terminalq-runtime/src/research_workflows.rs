//! Server-side slash research workflow planner and deterministic synthetic
//! fixtures (PRD-15 `R002`, `T1502`).
//!
//! Translates validated `/brief <TICKER>`, `/compare <T1> <T2...>`,
//! `/earnings <TICKER>`, and `/macro` invocations into explicit specialist
//! sweep plans (`Mara`, `Quill`, `Ledger`, `Vigil` -> `Atlas` synthesis)
//! composing PRD 12–14 read-only tools in live mode and deterministic offline
//! fixtures in synthetic mode with zero outbound network requests.
//!
//! Invariants:
//! - Pure safe Rust (`#![forbid(unsafe_code)]`, MSRV 1.85).
//! - Invalid ticker lists, empty `/compare` lists, or unsupported commands are
//!   rejected prior to spawning any partial turns.
//! - Synthetic execution is 100% deterministic from inputs and sequence base
//!   (no `SystemTime::now()`, no randomness, no outbound network I/O).
//! - Ledger outputs surface conflicts first (`conflict_count >= 1`).
//! - `VIGIL` dissent is always explicit and preserved (`is_dissent = true`,
//!   `dissent_present = true`).
//! - Every specialist step emits attributable tool receipts (`receipt_ids`).

#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use terminalq_finance::NightWireAgent;

/// Maximum number of tickers allowed in `/compare`.
pub const MAX_WORKFLOW_TICKERS: usize = 5;
/// Minimum number of tickers required by `/compare`.
pub const MIN_COMPARE_TICKERS: usize = 2;
/// Maximum character length for `raw_input` (`contracts/openapi.yaml`).
pub const MAX_RAW_INPUT_CHARS: usize = 240;
/// Maximum character length for `focus_note` (`contracts/openapi.yaml`).
pub const MAX_FOCUS_NOTE_CHARS: usize = 500;
/// Maximum character length for `MarketSymbol` (`^[A-Z0-9][A-Z0-9.-]{0,15}$`).
pub const MAX_MARKET_SYMBOL_LEN: usize = 16;

/// Deterministic UTC timestamp used by synthetic workflow fixtures.
pub const SYNTHETIC_WORKFLOW_TIMESTAMP_RFC3339: &str = "2026-12-31T22:10:00Z";

// PRD 12–14 canonical read-only tool identifiers matching `bot_tools_live.rs`.
pub const TOOL_MARKET_QUOTES: &str = "market_quotes";
pub const TOOL_MARKET_HISTORY: &str = "market_history";
pub const TOOL_FRED_MACRO: &str = "fred_macro";
pub const TOOL_SEC_EDGAR: &str = "sec_edgar";
pub const TOOL_SEC_FINANCIALS: &str = "sec_financials";
pub const TOOL_SEC_INSIDERS: &str = "sec_insiders";
pub const TOOL_SEC_FILING_SECTION: &str = "sec_filing_section";
pub const TOOL_QUANT_METRICS: &str = "quant_metrics";
pub const TOOL_COMPARE_TICKERS: &str = "compare_tickers";
pub const TOOL_DETERMINISTIC_CALCULATE: &str = "deterministic_calculate";
pub const TOOL_DOCUMENT_RETRIEVE: &str = "document_retrieve";

/// Supported keyboard-first composer slash research workflow verbs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResearchWorkflowCommand {
    Brief,
    Compare,
    Earnings,
    Macro,
}

impl ResearchWorkflowCommand {
    /// Parses a wire command string (`"brief"`, `"compare"`, `"earnings"`, `"macro"`).
    pub fn parse_wire(raw: &str) -> Option<Self> {
        match raw {
            "brief" => Some(Self::Brief),
            "compare" => Some(Self::Compare),
            "earnings" => Some(Self::Earnings),
            "macro" => Some(Self::Macro),
            _ => None,
        }
    }

    /// Parses a slash verb (e.g. `"/brief"`).
    pub fn parse_slash_verb(token: &str) -> Option<Self> {
        let verb = token.strip_prefix('/')?;
        Self::parse_wire(verb)
    }

    /// Canonical wire name matching `contracts/openapi.yaml`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Brief => "brief",
            Self::Compare => "compare",
            Self::Earnings => "earnings",
            Self::Macro => "macro",
        }
    }

    /// Canonical slash prefix rendered in room triggers.
    pub const fn slash_verb(self) -> &'static str {
        match self {
            Self::Brief => "/brief",
            Self::Compare => "/compare",
            Self::Earnings => "/earnings",
            Self::Macro => "/macro",
        }
    }
}

/// Execution status of a single specialist workflow step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResearchWorkflowStepStatus {
    Planned,
    Completed,
    Skipped,
    Failed,
}

/// Operating mode recorded on workflow execution results.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResearchWorkflowMode {
    Synthetic,
    Live,
}

/// Terminal status of a workflow run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResearchWorkflowRunStatus {
    Completed,
    Failed,
    Rejected,
}

/// Structured validation failure returned before any turn or mutation begins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowValidationError {
    pub field: &'static str,
    pub code: &'static str,
    pub message: String,
}

impl WorkflowValidationError {
    pub fn new(field: &'static str, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            field,
            code,
            message: message.into(),
        }
    }
}

impl fmt::Display for WorkflowValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {} ({})", self.field, self.message, self.code)
    }
}

impl std::error::Error for WorkflowValidationError {}

/// Validated slash workflow invocation ready for planning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedWorkflowInvocation {
    pub command: ResearchWorkflowCommand,
    pub tickers: Vec<String>,
    pub raw_input: String,
    pub focus_note: Option<String>,
}

/// Planned specialist step in a research workflow sweep.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedWorkflowStep {
    pub step_order: u32,
    pub agent: NightWireAgent,
    pub bot_id: String,
    pub role_label: String,
    pub tool_ids: Vec<String>,
    pub is_dissent: bool,
    pub is_synthesis: bool,
    pub objective: String,
}

/// Complete server-side specialist sweep plan (`Mara`, `Quill`, `Ledger`, `Vigil` -> `Atlas`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResearchWorkflowPlan {
    pub command: ResearchWorkflowCommand,
    pub tickers: Vec<String>,
    pub raw_input: String,
    pub focus_note: Option<String>,
    pub steps: Vec<PlannedWorkflowStep>,
}

/// Per-tool receipt generated during workflow execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowToolReceipt {
    pub receipt_id: String,
    pub bot_id: String,
    pub tool_id: String,
    pub status: String,
    pub source_label: String,
    pub summary: String,
}

/// Conflict-first Ledger finding surfaced ahead of confirming rows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowLedgerConflict {
    pub conflict_id: String,
    pub metric: String,
    pub primary_value: String,
    pub secondary_value: String,
    pub delta_note: String,
}

/// Executed specialist step output matching `ResearchWorkflowStep` plus room message content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutedWorkflowStep {
    pub step_order: u32,
    pub bot_id: String,
    pub role_label: String,
    pub tool_ids: Vec<String>,
    pub status: ResearchWorkflowStepStatus,
    pub contribution_id: Option<String>,
    pub receipt_ids: Vec<String>,
    pub summary: String,
    pub is_dissent: bool,
    pub contribution_kind: String,
    pub stance: Option<String>,
    pub message_title: String,
    pub message_body: String,
}

/// Authorized prior thesis recalled during `/brief` or `/earnings`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecalledPriorThesis {
    pub thesis_id: String,
    pub ticker: String,
    pub stance: String,
    pub reference_price_display: Option<String>,
    pub invalidation_trigger: String,
    pub recorded_at: String,
    pub target_review_at: Option<String>,
}

/// Complete deterministic synthetic workflow execution bundle ready for atomic persistence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyntheticWorkflowExecution {
    pub workflow_run_id: String,
    pub room_id: String,
    pub command: ResearchWorkflowCommand,
    pub tickers: Vec<String>,
    pub mode: ResearchWorkflowMode,
    pub status: ResearchWorkflowRunStatus,
    pub turn_id: String,
    pub trigger_contribution_id: String,
    pub trigger_title: String,
    pub trigger_body: String,
    pub steps: Vec<ExecutedWorkflowStep>,
    pub receipts: Vec<WorkflowToolReceipt>,
    pub conflicts: Vec<WorkflowLedgerConflict>,
    pub conflict_count: u32,
    pub dissent_present: bool,
    pub prior_theses_recalled: Vec<RecalledPriorThesis>,
    pub artifact_ids: Vec<String>,
    pub warnings: Vec<String>,
    pub created_at: String,
    pub completed_at: String,
}

/// Validates a market ticker symbol against `contracts/openapi.yaml`'s
/// `MarketSymbol` pattern (`^[A-Z0-9][A-Z0-9.-]{0,15}$`).
pub fn is_valid_market_symbol(symbol: &str) -> bool {
    let bytes = symbol.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_MARKET_SYMBOL_LEN {
        return false;
    }
    let first = bytes[0];
    if !(first.is_ascii_uppercase() || first.is_ascii_digit()) {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'.' || *b == b'-')
}

/// Validates a structured workflow invocation (`command`, optional `tickers`,
/// optional `raw_input`, optional `focus_note`) and returns a canonical
/// [`ValidatedWorkflowInvocation`] or a structured [`WorkflowValidationError`].
pub fn validate_workflow_invocation(
    command_raw: &str,
    tickers_opt: Option<&[String]>,
    raw_input_opt: Option<&str>,
    focus_note_opt: Option<&str>,
) -> Result<ValidatedWorkflowInvocation, WorkflowValidationError> {
    let Some(command) = ResearchWorkflowCommand::parse_wire(command_raw) else {
        return Err(WorkflowValidationError::new(
            "command",
            "unsupported_command",
            "Supported slash workflows are brief, compare, earnings, and macro.",
        ));
    };

    let focus_note = match focus_note_opt {
        None => None,
        Some(raw) => {
            if raw.chars().count() > MAX_FOCUS_NOTE_CHARS {
                return Err(WorkflowValidationError::new(
                    "focus_note",
                    "focus_note_too_long",
                    "focus_note must be at most 500 characters.",
                ));
            }
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_owned())
            }
        }
    };

    let mut raw_tickers: Option<Vec<String>> = None;
    let normalized_raw_input = match raw_input_opt {
        None => None,
        Some(raw) => {
            if raw.chars().count() > MAX_RAW_INPUT_CHARS {
                return Err(WorkflowValidationError::new(
                    "raw_input",
                    "raw_input_too_long",
                    "raw_input must be at most 240 characters.",
                ));
            }
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(WorkflowValidationError::new(
                    "raw_input",
                    "empty_raw_input",
                    "raw_input must not be empty when provided.",
                ));
            }
            if trimmed.starts_with('/') {
                let mut parts = trimmed.split_whitespace();
                let verb_token = parts.next().unwrap_or_default();
                let Some(parsed_cmd) = ResearchWorkflowCommand::parse_slash_verb(verb_token) else {
                    return Err(WorkflowValidationError::new(
                        "raw_input",
                        "unsupported_command",
                        "Unsupported slash command. Use /brief, /compare, /earnings, or /macro.",
                    ));
                };
                if parsed_cmd != command {
                    return Err(WorkflowValidationError::new(
                        "raw_input",
                        "command_mismatch",
                        format!(
                            "raw_input command {} does not match requested command {}.",
                            parsed_cmd.slash_verb(),
                            command.slash_verb()
                        ),
                    ));
                }
                let args: Vec<String> = parts.map(str::to_owned).collect();
                raw_tickers = Some(args);
            }
            Some(trimmed.to_owned())
        }
    };

    let candidate_tickers: Vec<String> = match tickers_opt {
        Some(explicit) => explicit.to_vec(),
        None => raw_tickers.clone().unwrap_or_default(),
    };

    if let (Some(explicit), Some(parsed_from_raw)) = (tickers_opt, raw_tickers.as_ref()) {
        if !parsed_from_raw.is_empty() && explicit != parsed_from_raw.as_slice() {
            return Err(WorkflowValidationError::new(
                "tickers",
                "ticker_list_mismatch",
                "tickers array does not match ticker arguments in raw_input.",
            ));
        }
    }

    if candidate_tickers.len() > MAX_WORKFLOW_TICKERS {
        return Err(WorkflowValidationError::new(
            "tickers",
            "too_many_tickers",
            format!("Provide at most {MAX_WORKFLOW_TICKERS} tickers."),
        ));
    }

    let mut seen = BTreeSet::new();
    for ticker in &candidate_tickers {
        if !is_valid_market_symbol(ticker) {
            return Err(WorkflowValidationError::new(
                "tickers",
                "invalid_ticker",
                format!(
                    "Invalid ticker '{ticker}'. Use uppercase alphanumeric symbols with optional '.' or '-' (max 16 chars)."
                ),
            ));
        }
        if !seen.insert(ticker.as_str()) {
            return Err(WorkflowValidationError::new(
                "tickers",
                "duplicate_ticker",
                format!("Duplicate ticker '{ticker}' is not allowed."),
            ));
        }
    }

    match command {
        ResearchWorkflowCommand::Brief | ResearchWorkflowCommand::Earnings => {
            if candidate_tickers.len() != 1 {
                return Err(WorkflowValidationError::new(
                    "tickers",
                    "invalid_ticker_count",
                    format!(
                        "{} requires exactly 1 valid ticker symbol.",
                        command.slash_verb()
                    ),
                ));
            }
        }
        ResearchWorkflowCommand::Compare => {
            if candidate_tickers.len() < MIN_COMPARE_TICKERS {
                return Err(WorkflowValidationError::new(
                    "tickers",
                    "invalid_ticker_count",
                    format!(
                        "/compare requires {MIN_COMPARE_TICKERS} to {MAX_WORKFLOW_TICKERS} unique valid ticker symbols."
                    ),
                ));
            }
        }
        ResearchWorkflowCommand::Macro => {
            if !candidate_tickers.is_empty() {
                return Err(WorkflowValidationError::new(
                    "tickers",
                    "unexpected_tickers",
                    "/macro does not accept ticker arguments.",
                ));
            }
        }
    }

    let canonical_raw = normalized_raw_input.unwrap_or_else(|| {
        if candidate_tickers.is_empty() {
            command.slash_verb().to_owned()
        } else {
            format!("{} {}", command.slash_verb(), candidate_tickers.join(" "))
        }
    });

    Ok(ValidatedWorkflowInvocation {
        command,
        tickers: candidate_tickers,
        raw_input: canonical_raw,
        focus_note,
    })
}

/// Parses a standalone slash command string (e.g. `"/brief AAPL"` or
/// `"/compare NVDA AMD SOXX"`) into a validated invocation.
pub fn parse_slash_command(
    raw_input: &str,
    focus_note: Option<&str>,
) -> Result<ValidatedWorkflowInvocation, WorkflowValidationError> {
    let trimmed = raw_input.trim();
    if trimmed.is_empty() {
        return Err(WorkflowValidationError::new(
            "raw_input",
            "empty_raw_input",
            "Slash command must not be empty.",
        ));
    }
    let first = trimmed.split_whitespace().next().unwrap_or_default();
    let Some(cmd) = ResearchWorkflowCommand::parse_slash_verb(first) else {
        return Err(WorkflowValidationError::new(
            "command",
            "unsupported_command",
            "Unsupported slash command. Use /brief, /compare, /earnings, or /macro.",
        ));
    };
    validate_workflow_invocation(cmd.as_str(), None, Some(trimmed), focus_note)
}

/// Builds the explicit specialist sweep plan (`Mara`, `Quill`, `Ledger`, `Vigil` -> `Atlas`)
/// composing PRD 12–14 read-only tools for a validated invocation.
pub fn plan_research_workflow(invocation: &ValidatedWorkflowInvocation) -> ResearchWorkflowPlan {
    let target_label = if invocation.tickers.is_empty() {
        "US Macro & Rates Regime".to_owned()
    } else {
        invocation.tickers.join(", ")
    };

    let (mara_tools, quill_tools, ledger_tools, vigil_tools, atlas_tools) = match invocation.command
    {
        ResearchWorkflowCommand::Brief => (
            vec![
                TOOL_MARKET_QUOTES.to_owned(),
                TOOL_MARKET_HISTORY.to_owned(),
                TOOL_FRED_MACRO.to_owned(),
            ],
            vec![
                TOOL_SEC_EDGAR.to_owned(),
                TOOL_SEC_FINANCIALS.to_owned(),
                TOOL_SEC_FILING_SECTION.to_owned(),
                TOOL_DOCUMENT_RETRIEVE.to_owned(),
            ],
            vec![
                TOOL_QUANT_METRICS.to_owned(),
                TOOL_DETERMINISTIC_CALCULATE.to_owned(),
                TOOL_SEC_FINANCIALS.to_owned(),
            ],
            vec![
                TOOL_SEC_INSIDERS.to_owned(),
                TOOL_QUANT_METRICS.to_owned(),
                TOOL_DOCUMENT_RETRIEVE.to_owned(),
            ],
            vec![TOOL_DETERMINISTIC_CALCULATE.to_owned()],
        ),
        ResearchWorkflowCommand::Compare => (
            vec![
                TOOL_MARKET_QUOTES.to_owned(),
                TOOL_MARKET_HISTORY.to_owned(),
                TOOL_COMPARE_TICKERS.to_owned(),
            ],
            vec![
                TOOL_SEC_EDGAR.to_owned(),
                TOOL_SEC_FINANCIALS.to_owned(),
                TOOL_DOCUMENT_RETRIEVE.to_owned(),
            ],
            vec![
                TOOL_COMPARE_TICKERS.to_owned(),
                TOOL_QUANT_METRICS.to_owned(),
                TOOL_DETERMINISTIC_CALCULATE.to_owned(),
            ],
            vec![
                TOOL_QUANT_METRICS.to_owned(),
                TOOL_SEC_INSIDERS.to_owned(),
                TOOL_DOCUMENT_RETRIEVE.to_owned(),
            ],
            vec![
                TOOL_COMPARE_TICKERS.to_owned(),
                TOOL_DETERMINISTIC_CALCULATE.to_owned(),
            ],
        ),
        ResearchWorkflowCommand::Earnings => (
            vec![
                TOOL_MARKET_QUOTES.to_owned(),
                TOOL_MARKET_HISTORY.to_owned(),
                TOOL_FRED_MACRO.to_owned(),
            ],
            vec![
                TOOL_SEC_EDGAR.to_owned(),
                TOOL_SEC_FINANCIALS.to_owned(),
                TOOL_SEC_FILING_SECTION.to_owned(),
                TOOL_DOCUMENT_RETRIEVE.to_owned(),
            ],
            vec![
                TOOL_SEC_FINANCIALS.to_owned(),
                TOOL_QUANT_METRICS.to_owned(),
                TOOL_DETERMINISTIC_CALCULATE.to_owned(),
            ],
            vec![
                TOOL_SEC_INSIDERS.to_owned(),
                TOOL_SEC_FILING_SECTION.to_owned(),
                TOOL_DOCUMENT_RETRIEVE.to_owned(),
            ],
            vec![TOOL_DETERMINISTIC_CALCULATE.to_owned()],
        ),
        ResearchWorkflowCommand::Macro => (
            vec![
                TOOL_FRED_MACRO.to_owned(),
                TOOL_MARKET_QUOTES.to_owned(),
                TOOL_MARKET_HISTORY.to_owned(),
            ],
            vec![TOOL_DOCUMENT_RETRIEVE.to_owned(), TOOL_SEC_EDGAR.to_owned()],
            vec![
                TOOL_FRED_MACRO.to_owned(),
                TOOL_QUANT_METRICS.to_owned(),
                TOOL_DETERMINISTIC_CALCULATE.to_owned(),
            ],
            vec![
                TOOL_FRED_MACRO.to_owned(),
                TOOL_QUANT_METRICS.to_owned(),
                TOOL_DOCUMENT_RETRIEVE.to_owned(),
            ],
            vec![TOOL_DETERMINISTIC_CALCULATE.to_owned()],
        ),
    };

    let steps = vec![
        PlannedWorkflowStep {
            step_order: 1,
            agent: NightWireAgent::Mara,
            bot_id: NightWireAgent::Mara.principal_id().to_owned(),
            role_label: "MARA · Macro & Market".to_owned(),
            tool_ids: mara_tools,
            is_dissent: false,
            is_synthesis: false,
            objective: format!("Sweep market price action and macro tape for {target_label}."),
        },
        PlannedWorkflowStep {
            step_order: 2,
            agent: NightWireAgent::Quill,
            bot_id: NightWireAgent::Quill.principal_id().to_owned(),
            role_label: "QUILL · Filings & Vault".to_owned(),
            tool_ids: quill_tools,
            is_dissent: false,
            is_synthesis: false,
            objective: format!(
                "Pull primary SEC filings and authorized room vault excerpts for {target_label}."
            ),
        },
        PlannedWorkflowStep {
            step_order: 3,
            agent: NightWireAgent::Ledger,
            bot_id: NightWireAgent::Ledger.principal_id().to_owned(),
            role_label: "LEDGER · Valuation & Conflicts".to_owned(),
            tool_ids: ledger_tools,
            is_dissent: false,
            is_synthesis: false,
            objective: format!(
                "Reconcile quantitative metrics and surface source conflicts first for {target_label}."
            ),
        },
        PlannedWorkflowStep {
            step_order: 4,
            agent: NightWireAgent::Vigil,
            bot_id: NightWireAgent::Vigil.principal_id().to_owned(),
            role_label: "VIGIL · Risk & Dissent".to_owned(),
            tool_ids: vigil_tools,
            is_dissent: true,
            is_synthesis: false,
            objective: format!(
                "Challenge consensus assumptions and record explicit downside dissent for {target_label}."
            ),
        },
        PlannedWorkflowStep {
            step_order: 5,
            agent: NightWireAgent::Atlas,
            bot_id: NightWireAgent::Atlas.principal_id().to_owned(),
            role_label: "ATLAS · Desk Synthesis".to_owned(),
            tool_ids: atlas_tools,
            is_dissent: false,
            is_synthesis: true,
            objective: format!(
                "Synthesize specialist receipts, conflict-first Ledger rows, and VIGIL dissent for {target_label}."
            ),
        },
    ];

    ResearchWorkflowPlan {
        command: invocation.command,
        tickers: invocation.tickers.clone(),
        raw_input: invocation.raw_input.clone(),
        focus_note: invocation.focus_note.clone(),
        steps,
    }
}

/// Deterministic synthetic profile for a single ticker symbol.
#[derive(Debug, Clone)]
struct SyntheticTickerFixture {
    symbol: String,
    price_display: String,
    change_30d_display: String,
    annualized_vol_display: String,
    filing_ref: String,
    revenue_growth_display: String,
    gross_margin_display: String,
    conflict_metric: String,
    conflict_primary: String,
    conflict_secondary: String,
    conflict_delta: String,
    dissent_thesis: String,
}

fn synthetic_ticker_fixture(symbol: &str) -> SyntheticTickerFixture {
    match symbol {
        "AAPL" => SyntheticTickerFixture {
            symbol: "AAPL".to_owned(),
            price_display: "$228.40".to_owned(),
            change_30d_display: "+4.2%".to_owned(),
            annualized_vol_display: "21.4%".to_owned(),
            filing_ref: "10-Q FY2026 Q3 (filed 2026-08-01)".to_owned(),
            revenue_growth_display: "+6.1% YoY".to_owned(),
            gross_margin_display: "46.3%".to_owned(),
            conflict_metric: "Services YoY Growth".to_owned(),
            conflict_primary: "13.2% (SEC 10-Q footnote)".to_owned(),
            conflict_secondary: "14.1% (consensus tape)".to_owned(),
            conflict_delta: "-90 bps primary vs consensus".to_owned(),
            dissent_thesis: "Hardware upgrade cycle deceleration in Greater China and regulatory fee compression on Services cap multiple expansion above 30x.".to_owned(),
        },
        "NVDA" => SyntheticTickerFixture {
            symbol: "NVDA".to_owned(),
            price_display: "$139.80".to_owned(),
            change_30d_display: "+8.7%".to_owned(),
            annualized_vol_display: "44.8%".to_owned(),
            filing_ref: "10-Q FY2027 Q2 (filed 2026-08-28)".to_owned(),
            revenue_growth_display: "+54.0% YoY".to_owned(),
            gross_margin_display: "73.8%".to_owned(),
            conflict_metric: "Data Center Gross Margin".to_owned(),
            conflict_primary: "73.8% (GAAP 10-Q)".to_owned(),
            conflict_secondary: "75.2% (non-GAAP street model)".to_owned(),
            conflict_delta: "-140 bps GAAP vs street".to_owned(),
            dissent_thesis: "Hyperscaler capex concentration (top 4 customers >45% of revenue) and custom ASIC substitution create asymmetric downside if rack ramp slips.".to_owned(),
        },
        "AMD" => SyntheticTickerFixture {
            symbol: "AMD".to_owned(),
            price_display: "$162.15".to_owned(),
            change_30d_display: "+5.1%".to_owned(),
            annualized_vol_display: "39.6%".to_owned(),
            filing_ref: "10-Q FY2026 Q2 (filed 2026-08-05)".to_owned(),
            revenue_growth_display: "+22.4% YoY".to_owned(),
            gross_margin_display: "52.9%".to_owned(),
            conflict_metric: "Data Center GPU Run-Rate".to_owned(),
            conflict_primary: "$5.4B annualized (10-Q segment)".to_owned(),
            conflict_secondary: "$6.0B sell-side estimate".to_owned(),
            conflict_delta: "-$0.6B primary vs street".to_owned(),
            dissent_thesis: "Software ecosystem lock-in and embedded segment softness leave limited margin of safety if enterprise CPU refresh stalls.".to_owned(),
        },
        "SOXX" => SyntheticTickerFixture {
            symbol: "SOXX".to_owned(),
            price_display: "$241.60".to_owned(),
            change_30d_display: "+6.4%".to_owned(),
            annualized_vol_display: "31.2%".to_owned(),
            filing_ref: "N-PORT Basket Snapshot (2026-09-30)".to_owned(),
            revenue_growth_display: "+18.7% weighted".to_owned(),
            gross_margin_display: "58.1% weighted".to_owned(),
            conflict_metric: "Top-5 Constituent Weight".to_owned(),
            conflict_primary: "39.4% (issuer holdings CSV)".to_owned(),
            conflict_secondary: "37.8% (fact sheet lag)".to_owned(),
            conflict_delta: "+160 bps concentration drift".to_owned(),
            dissent_thesis: "Semi-cycle inventory normalization and export-control headline risk correlate all top holdings simultaneously during drawdowns.".to_owned(),
        },
        other => {
            let mut hasher = Sha256::new();
            hasher.update(b"tq_synthetic_ticker:");
            hasher.update(other.as_bytes());
            let digest = hasher.finalize();
            let price_cents = 4500u64 + (u64::from(digest[0]) * 125) + u64::from(digest[1]);
            let price_whole = price_cents / 100;
            let price_frac = price_cents % 100;
            let chg_tenths = (i32::from(digest[2] % 19) - 9) * 5;
            let vol_tenths = 180 + u32::from(digest[3] % 220);
            let rev_tenths = 40 + u32::from(digest[4] % 180);
            let gm_tenths = 320 + (u32::from(digest[5]) * 2) % 340;
            SyntheticTickerFixture {
                symbol: other.to_owned(),
                price_display: format!("${price_whole}.{price_frac:02}"),
                change_30d_display: if chg_tenths >= 0 {
                    format!("+{}.{}%", chg_tenths / 10, chg_tenths % 10)
                } else {
                    let abs = chg_tenths.unsigned_abs();
                    format!("-{}.{}%", abs / 10, abs % 10)
                },
                annualized_vol_display: format!("{}.{}%", vol_tenths / 10, vol_tenths % 10),
                filing_ref: format!("10-Q FY2026 Q3 ({other}, filed 2026-08-14)"),
                revenue_growth_display: format!("+{}.{}% YoY", rev_tenths / 10, rev_tenths % 10),
                gross_margin_display: format!("{}.{}%", gm_tenths / 10, gm_tenths % 10),
                conflict_metric: format!("{other} Operating Margin"),
                conflict_primary: format!(
                    "{}.{}% (GAAP 10-Q)",
                    (gm_tenths / 2) / 10,
                    (gm_tenths / 2) % 10
                ),
                conflict_secondary: format!(
                    "{}.{}% (adjusted tape)",
                    (gm_tenths / 2 + 12) / 10,
                    (gm_tenths / 2 + 12) % 10
                ),
                conflict_delta: "-120 bps GAAP vs adjusted".to_owned(),
                dissent_thesis: format!(
                    "Valuation for {other} assumes uninterrupted margin expansion while working-capital intensity and rate sensitivity remain elevated."
                ),
            }
        }
    }
}

fn short_hex_digest(seed: &str, byte_len: usize) -> String {
    let mut hasher = Sha256::new();
    hasher.update(seed.as_bytes());
    let digest = hasher.finalize();
    let clamped = byte_len.min(digest.len());
    let mut out = String::with_capacity(clamped * 2);
    for b in &digest[..clamped] {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn synthetic_tool_source_label(tool_id: &str) -> &'static str {
    match tool_id {
        TOOL_MARKET_QUOTES | TOOL_MARKET_HISTORY => "Synthetic Market Tape (offline)",
        TOOL_FRED_MACRO => "Synthetic FRED / Treasury Curve (offline)",
        TOOL_SEC_EDGAR | TOOL_SEC_FINANCIALS | TOOL_SEC_INSIDERS | TOOL_SEC_FILING_SECTION => {
            "Synthetic SEC EDGAR XBRL & Filings (offline)"
        }
        TOOL_QUANT_METRICS | TOOL_COMPARE_TICKERS | TOOL_DETERMINISTIC_CALCULATE => {
            "terminalq-finance deterministic calculator"
        }
        TOOL_DOCUMENT_RETRIEVE => "Synthetic Local Document Vault (offline)",
        _ => "Synthetic Local Tool (offline)",
    }
}

/// Executes a planned research workflow deterministically against offline
/// synthetic fixtures. Performs zero outbound network requests and never reads
/// wall-clock system time.
pub fn execute_synthetic_workflow(
    room_id: &str,
    plan: &ResearchWorkflowPlan,
    sequence_base: u64,
    prior_theses_recalled: Vec<RecalledPriorThesis>,
    timestamp_rfc3339: Option<&str>,
) -> SyntheticWorkflowExecution {
    let ts = timestamp_rfc3339
        .unwrap_or(SYNTHETIC_WORKFLOW_TIMESTAMP_RFC3339)
        .to_owned();
    let ticker_key = plan.tickers.join(",");
    let focus_key = plan.focus_note.as_deref().unwrap_or("");
    let run_seed = format!(
        "tq_wf_synthetic|{room_id}|{}|{ticker_key}|{focus_key}|{sequence_base}",
        plan.command.as_str()
    );
    let run_hex = short_hex_digest(&run_seed, 6); // 12 hex chars
    let step_hex = short_hex_digest(&run_seed, 5); // 10 hex chars

    let workflow_run_id = format!("wfr_{run_hex}");
    let turn_id = format!("trn_wf_{run_hex}");
    let trigger_contribution_id = format!("ctb_wf_trg_{run_hex}");
    let ledger_artifact_id = format!("art_wf_ledger_{step_hex}");
    let brief_artifact_id = format!("art_wf_brief_{step_hex}");

    let fixtures: Vec<SyntheticTickerFixture> = plan
        .tickers
        .iter()
        .map(|t| synthetic_ticker_fixture(t))
        .collect();

    let conflicts = build_synthetic_conflicts(plan.command, &fixtures, &step_hex);
    let conflict_count = u32::try_from(conflicts.len()).unwrap_or(u32::MAX);

    let focus_suffix = match plan.focus_note.as_deref() {
        Some(note) => format!(" Focus: {note}"),
        None => String::new(),
    };
    let trigger_title = format!(
        "{} workflow",
        if plan.tickers.is_empty() {
            plan.command.slash_verb().to_owned()
        } else {
            format!("{} {}", plan.command.slash_verb(), plan.tickers.join(" "))
        }
    );
    let trigger_body = format!("{}{}", plan.raw_input, focus_suffix);

    let mut receipts = Vec::new();
    let mut executed_steps = Vec::with_capacity(plan.steps.len());

    for step in &plan.steps {
        let contribution_id = format!("ctb_wf_{step_hex}_s{}", step.step_order);
        let mut step_receipt_ids = Vec::with_capacity(step.tool_ids.len());
        for (idx, tool_id) in step.tool_ids.iter().enumerate() {
            let receipt_id = format!("rcp_wf_{step_hex}_s{}_t{}", step.step_order, idx + 1);
            let target = if plan.tickers.is_empty() {
                "US macro regime".to_owned()
            } else {
                plan.tickers.join(", ")
            };
            receipts.push(WorkflowToolReceipt {
                receipt_id: receipt_id.clone(),
                bot_id: step.bot_id.clone(),
                tool_id: tool_id.clone(),
                status: "ok".to_owned(),
                source_label: synthetic_tool_source_label(tool_id).to_owned(),
                summary: format!(
                    "{tool_id} completed offline for {target} (synthetic deterministic fixture)."
                ),
            });
            step_receipt_ids.push(receipt_id);
        }

        let (summary, message_title, message_body, contribution_kind, stance) =
            build_synthetic_step_narrative(
                plan.command,
                step,
                &fixtures,
                &conflicts,
                &step_receipt_ids,
                &prior_theses_recalled,
            );

        executed_steps.push(ExecutedWorkflowStep {
            step_order: step.step_order,
            bot_id: step.bot_id.clone(),
            role_label: step.role_label.clone(),
            tool_ids: step.tool_ids.clone(),
            status: ResearchWorkflowStepStatus::Completed,
            contribution_id: Some(contribution_id),
            receipt_ids: step_receipt_ids,
            summary,
            is_dissent: step.is_dissent,
            contribution_kind,
            stance,
            message_title,
            message_body,
        });
    }

    let dissent_present = executed_steps.iter().any(|s| s.is_dissent);

    SyntheticWorkflowExecution {
        workflow_run_id,
        room_id: room_id.to_owned(),
        command: plan.command,
        tickers: plan.tickers.clone(),
        mode: ResearchWorkflowMode::Synthetic,
        status: ResearchWorkflowRunStatus::Completed,
        turn_id,
        trigger_contribution_id,
        trigger_title,
        trigger_body,
        steps: executed_steps,
        receipts,
        conflicts,
        conflict_count,
        dissent_present,
        prior_theses_recalled,
        artifact_ids: vec![ledger_artifact_id, brief_artifact_id],
        warnings: Vec::new(),
        created_at: ts.clone(),
        completed_at: ts,
    }
}

fn build_synthetic_conflicts(
    command: ResearchWorkflowCommand,
    fixtures: &[SyntheticTickerFixture],
    step_hex: &str,
) -> Vec<WorkflowLedgerConflict> {
    match command {
        ResearchWorkflowCommand::Macro => vec![WorkflowLedgerConflict {
            conflict_id: format!("cnf_{step_hex}_1"),
            metric: "2s10s Treasury Slope vs Core PCE".to_owned(),
            primary_value: "+18 bps (Treasury XML) / 2.7% Core PCE (FRED)".to_owned(),
            secondary_value: "Market pricing 75 bps cuts in 12m".to_owned(),
            delta_note: "Sticky services inflation conflicts with aggressive front-end cut pricing"
                .to_owned(),
        }],
        ResearchWorkflowCommand::Compare => fixtures
            .iter()
            .take(2)
            .enumerate()
            .map(|(i, f)| WorkflowLedgerConflict {
                conflict_id: format!("cnf_{step_hex}_{}", i + 1),
                metric: f.conflict_metric.clone(),
                primary_value: f.conflict_primary.clone(),
                secondary_value: f.conflict_secondary.clone(),
                delta_note: f.conflict_delta.clone(),
            })
            .collect(),
        ResearchWorkflowCommand::Brief | ResearchWorkflowCommand::Earnings => fixtures
            .first()
            .map(|f| {
                vec![WorkflowLedgerConflict {
                    conflict_id: format!("cnf_{step_hex}_1"),
                    metric: f.conflict_metric.clone(),
                    primary_value: f.conflict_primary.clone(),
                    secondary_value: f.conflict_secondary.clone(),
                    delta_note: f.conflict_delta.clone(),
                }]
            })
            .unwrap_or_default(),
    }
}

fn build_synthetic_step_narrative(
    command: ResearchWorkflowCommand,
    step: &PlannedWorkflowStep,
    fixtures: &[SyntheticTickerFixture],
    conflicts: &[WorkflowLedgerConflict],
    receipt_ids: &[String],
    prior_theses: &[RecalledPriorThesis],
) -> (String, String, String, String, Option<String>) {
    let receipts_csv = receipt_ids.join(", ");
    let target = if fixtures.is_empty() {
        "US Macro & Rates".to_owned()
    } else {
        fixtures
            .iter()
            .map(|f| f.symbol.as_str())
            .collect::<Vec<_>>()
            .join(" / ")
    };

    match step.agent {
        NightWireAgent::Mara => {
            let tape = if fixtures.is_empty() {
                "UST 2Y 4.12%, UST 10Y 4.30% (+18 bps 2s10s), Core PCE 2.7% YoY, Unemployment 4.1%."
                    .to_owned()
            } else {
                fixtures
                    .iter()
                    .map(|f| {
                        format!(
                            "{} {} (30d {}, ann. vol {})",
                            f.symbol,
                            f.price_display,
                            f.change_30d_display,
                            f.annualized_vol_display
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("; ")
            };
            let summary = format!("MARA market & macro tape for {target}: {tape}");
            let body = format!(
                "**MARA · Macro & Market ({} {target})**\n- Tape: {tape}\n- Tool receipts: `{receipts_csv}`",
                command.slash_verb()
            );
            (
                summary,
                format!("MARA · {target}"),
                body,
                "dispatch".to_owned(),
                Some("neutral".to_owned()),
            )
        }
        NightWireAgent::Quill => {
            let filings = if fixtures.is_empty() {
                "FOMC minutes + BLS CPI/PCE release notes indexed from offline synthetic vault."
                    .to_owned()
            } else {
                fixtures
                    .iter()
                    .map(|f| {
                        format!(
                            "{}: {} (Rev {}, GM {})",
                            f.symbol,
                            f.filing_ref,
                            f.revenue_growth_display,
                            f.gross_margin_display
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("; ")
            };
            let summary = format!("QUILL primary filings & vault sweep for {target}: {filings}");
            let body = format!(
                "**QUILL · Filings & Vault ({} {target})**\n- Primary filings: {filings}\n- Tool receipts: `{receipts_csv}`",
                command.slash_verb()
            );
            (
                summary,
                format!("QUILL · {target}"),
                body,
                "dispatch".to_owned(),
                Some("supports".to_owned()),
            )
        }
        NightWireAgent::Ledger => {
            let conflict_lines = conflicts
                .iter()
                .map(|c| {
                    format!(
                        "[CONFLICT] {}: Primary {} vs Secondary {} ({})",
                        c.metric, c.primary_value, c.secondary_value, c.delta_note
                    )
                })
                .collect::<Vec<_>>()
                .join("\n- ");
            let first_conflict = conflicts
                .first()
                .map(|c| format!("[CONFLICT] {}: {}", c.metric, c.delta_note))
                .unwrap_or_else(|| "No source conflicts detected.".to_owned());
            let summary = format!(
                "LEDGER conflict-first audit ({} conflict(s)): {first_conflict}",
                conflicts.len()
            );
            let body = format!(
                "**LEDGER · Conflict-First Valuation ({} {target})**\n- {conflict_lines}\n- Tool receipts: `{receipts_csv}`",
                command.slash_verb()
            );
            (
                summary,
                format!("LEDGER · Conflict-First Audit ({target})"),
                body,
                "dispatch".to_owned(),
                Some("neutral".to_owned()),
            )
        }
        NightWireAgent::Vigil => {
            let dissent = if fixtures.is_empty() {
                "VIGIL dissent: Policy transmission lags and fiscal term-premium expansion risk re-steepening the long end even if headline inflation cools.".to_owned()
            } else {
                let joined = fixtures
                    .iter()
                    .map(|f| format!("{}: {}", f.symbol, f.dissent_thesis))
                    .collect::<Vec<_>>()
                    .join(" ");
                format!("VIGIL dissent: {joined}")
            };
            let summary = truncate_summary(&dissent, 580);
            let body = format!(
                "**VIGIL · Risk & Dissent ({} {target})**\n- {dissent}\n- Tool receipts: `{receipts_csv}`",
                command.slash_verb()
            );
            (
                summary,
                format!("VIGIL · Dissent ({target})"),
                body,
                "dispatch".to_owned(),
                Some("challenges".to_owned()),
            )
        }
        NightWireAgent::Atlas => {
            let prior_note = if prior_theses.is_empty() {
                "No prior room thesis on file for this scope.".to_owned()
            } else {
                let cited = prior_theses
                    .iter()
                    .map(|t| {
                        let ref_price = t
                            .reference_price_display
                            .as_deref()
                            .map(|p| format!(" @ {p}"))
                            .unwrap_or_default();
                        let review_at = t
                            .target_review_at
                            .as_deref()
                            .map(|ts| format!(", target review: {ts}"))
                            .unwrap_or_default();
                        format!(
                            "{} prior stance={}{ref_price} (invalidation: {}{review_at}; recorded: {})",
                            t.ticker, t.stance, t.invalidation_trigger, t.recorded_at
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("; ");
                format!(
                    "Prior thesis recall: {cited}. What changed: compare latest tape, filings, and dissent against the prior stance and invalidation trigger."
                )
            };
            let summary = truncate_summary(
                &format!(
                    "ATLAS synthesis for {} {target}: {} conflict(s) surfaced first by LEDGER; VIGIL dissent preserved verbatim. {prior_note}",
                    command.slash_verb(),
                    conflicts.len()
                ),
                580,
            );
            let body = format!(
                "**ATLAS · Desk Synthesis ({} {target})**\n- Reconciled MARA tape, QUILL primary filings, LEDGER conflict-first rows ({} conflict(s)), and VIGIL dissent.\n- {prior_note}\n- Tool receipts: `{receipts_csv}`",
                command.slash_verb(),
                conflicts.len()
            );
            (
                summary,
                format!("ATLAS · Synthesis ({target})"),
                body,
                "synthesis".to_owned(),
                Some("neutral".to_owned()),
            )
        }
    }
}

fn truncate_summary(raw: &str, max_chars: usize) -> String {
    if raw.chars().count() <= max_chars {
        return raw.to_owned();
    }
    let mut out: String = raw.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brief_and_compare_synthetic_workflows_are_deterministic_with_conflicts_dissent_and_receipts()
    {
        let brief_inv =
            validate_workflow_invocation("brief", Some(&["AAPL".to_owned()]), None, None)
                .expect("valid /brief AAPL");
        let brief_plan = plan_research_workflow(&brief_inv);
        assert_eq!(brief_plan.steps.len(), 5);
        assert_eq!(brief_plan.steps[0].agent, NightWireAgent::Mara);
        assert_eq!(brief_plan.steps[1].agent, NightWireAgent::Quill);
        assert_eq!(brief_plan.steps[2].agent, NightWireAgent::Ledger);
        assert_eq!(brief_plan.steps[3].agent, NightWireAgent::Vigil);
        assert_eq!(brief_plan.steps[4].agent, NightWireAgent::Atlas);
        assert!(brief_plan.steps[3].is_dissent);
        assert!(brief_plan.steps[4].is_synthesis);

        let run_a = execute_synthetic_workflow("room_nw_01", &brief_plan, 10, Vec::new(), None);
        let run_b = execute_synthetic_workflow("room_nw_01", &brief_plan, 10, Vec::new(), None);
        assert_eq!(run_a, run_b, "synthetic /brief must be 100% deterministic");
        assert!(run_a.conflict_count >= 1);
        assert!(run_a.dissent_present);
        assert!(run_a.steps.iter().all(|s| !s.receipt_ids.is_empty()));
        assert!(run_a.steps[2].summary.contains("[CONFLICT]"));
        assert!(run_a.steps[3].is_dissent);
        assert_eq!(run_a.steps[3].stance.as_deref(), Some("challenges"));
        assert_eq!(run_a.steps[4].contribution_kind, "synthesis");

        let cmp_inv = parse_slash_command("/compare NVDA AMD", Some("margin trajectory"))
            .expect("valid /compare NVDA AMD");
        let cmp_plan = plan_research_workflow(&cmp_inv);
        let cmp_run = execute_synthetic_workflow("room_nw_01", &cmp_plan, 11, Vec::new(), None);
        assert_eq!(cmp_run.tickers, vec!["NVDA", "AMD"]);
        assert_eq!(cmp_run.conflict_count, 2);
        assert!(cmp_run.dissent_present);
        assert!(
            cmp_run.steps[0]
                .tool_ids
                .contains(&TOOL_COMPARE_TICKERS.to_owned())
        );
        assert!(
            cmp_run.steps[1]
                .tool_ids
                .contains(&TOOL_DOCUMENT_RETRIEVE.to_owned())
        );
    }

    #[test]
    fn earnings_and_macro_plans_compose_prd_12_to_14_tools() {
        let earn_inv = parse_slash_command("/earnings NVDA", None).expect("valid /earnings");
        let earn_plan = plan_research_workflow(&earn_inv);
        let earn_run = execute_synthetic_workflow("room_nw_01", &earn_plan, 12, Vec::new(), None);
        assert_eq!(earn_run.command, ResearchWorkflowCommand::Earnings);
        assert!(
            earn_run.steps[1]
                .tool_ids
                .contains(&TOOL_SEC_FILING_SECTION.to_owned())
        );
        assert!(
            earn_run.steps[3]
                .tool_ids
                .contains(&TOOL_SEC_INSIDERS.to_owned())
        );
        assert!(earn_run.dissent_present);

        let macro_inv = parse_slash_command("/macro", None).expect("valid /macro");
        let macro_plan = plan_research_workflow(&macro_inv);
        let macro_run = execute_synthetic_workflow("room_nw_01", &macro_plan, 13, Vec::new(), None);
        assert_eq!(macro_run.command, ResearchWorkflowCommand::Macro);
        assert!(macro_run.tickers.is_empty());
        assert!(
            macro_run.steps[0]
                .tool_ids
                .contains(&TOOL_FRED_MACRO.to_owned())
        );
        assert_eq!(macro_run.conflict_count, 1);
        assert!(macro_run.dissent_present);
    }

    #[test]
    fn rejects_invalid_tickers_empty_compare_and_unsupported_commands() {
        assert_eq!(
            validate_workflow_invocation("trade", Some(&["AAPL".to_owned()]), None, None)
                .unwrap_err()
                .code,
            "unsupported_command"
        );
        assert_eq!(
            parse_slash_command("/buy AAPL", None).unwrap_err().code,
            "unsupported_command"
        );
        assert_eq!(
            validate_workflow_invocation("compare", Some(&[]), None, None)
                .unwrap_err()
                .code,
            "invalid_ticker_count"
        );
        assert_eq!(
            validate_workflow_invocation("compare", Some(&["NVDA".to_owned()]), None, None)
                .unwrap_err()
                .code,
            "invalid_ticker_count"
        );
        assert_eq!(
            validate_workflow_invocation(
                "compare",
                Some(&["NVDA".to_owned(), "NVDA".to_owned()]),
                None,
                None
            )
            .unwrap_err()
            .code,
            "duplicate_ticker"
        );
        assert_eq!(
            validate_workflow_invocation("brief", Some(&["aapl".to_owned()]), None, None)
                .unwrap_err()
                .code,
            "invalid_ticker"
        );
        assert_eq!(
            validate_workflow_invocation("brief", Some(&["AAPL;DROP".to_owned()]), None, None)
                .unwrap_err()
                .code,
            "invalid_ticker"
        );
        assert_eq!(
            validate_workflow_invocation("macro", Some(&["AAPL".to_owned()]), None, None)
                .unwrap_err()
                .code,
            "unexpected_tickers"
        );
        assert_eq!(
            validate_workflow_invocation(
                "brief",
                Some(&["AAPL".to_owned()]),
                Some("/compare AAPL MSFT"),
                None
            )
            .unwrap_err()
            .code,
            "command_mismatch"
        );
    }
}
