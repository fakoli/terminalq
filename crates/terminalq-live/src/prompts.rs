//! Versioned structured JSON-schema prompts (`DispatchDraft`, `LedeDraft`) for
//! live five-agent Night Wire orchestration (`MARA`, `VIGIL`, `QUILL`, `LEDGER`
//! -> `ATLAS`) over `terminalq-runtime`'s `LocalAnvilAdapter` (PRD R010 / D002).
//!
//! Guarantees:
//! - Every specialist and Chief prompt carries an explicit schema version
//!   (`night_wire_live.v1`) and aligns strictly with `LocalAnvilAdapter`'s
//!   closed `BotOutputType::Contribution` JSON schema while disabling native
//!   tool execution.
//! - Private `ServiceBinding` portfolio holdings and calculations are scoped
//!   strictly to authorized `VIGIL` (and `ATLAS` synthesis when `VIGIL` ran
//!   over private data); `MARA`, `QUILL`, and `LEDGER` prompts never receive
//!   private holdings.
//! - Prompt construction fails closed if any credential-shaped marker,
//!   `vault_ref`, or private reasoning tag would enter the model prompt.

use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use terminalq_domain::bot::BotOutputType;
use terminalq_domain::policy::contains_sensitive_marker;
use terminalq_finance::{
    CapEvaluation, DispatchStance, MandateConfig, MegacapCluster, NightWireAgent,
};
use terminalq_runtime::harness::local_anvil::structured_output_schema;
use thiserror::Error;

use crate::adapters::{EvidenceEnvelope, EvidenceFreshnessStatus};
use crate::conflict_ledger::{ConflictLedgerReport, LiveObservationBatch};
use crate::grounding::GroundingDiscrepancy;
use crate::portfolio_ingest::ValidatedPortfolioBook;

/// Current version tag embedded in every live Night Wire prompt and parsed draft.
pub const LIVE_PROMPT_SCHEMA_VERSION: &str = "night_wire_live.v1";

/// Maximum permitted prompt payload length emitted by this builder (128 KiB,
/// comfortably under `LocalAnvilAdapter`'s 512 KiB bound).
pub const MAX_LIVE_PROMPT_BYTES: usize = 128 * 1024;

/// Maximum characters allowed per individual draft text field.
const MAX_DRAFT_FIELD_CHARS: usize = 2000;

/// Forbidden internal reasoning or prompt-injection leak markers rejected on
/// parsed model drafts.
const FORBIDDEN_DRAFT_MARKERS: &[&str] = &[
    "<think>",
    "</think>",
    "<reasoning>",
    "</reasoning>",
    "chain_of_thought",
    "private_reasoning",
    "hidden_instruction",
    "system_prompt",
    "<<sys>>",
    "<|/sys|>",
];

/// Structured specialist dispatch draft parsed from a live local-model
/// `Contribution` payload (`MARA`, `VIGIL`, `QUILL`, `LEDGER`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DispatchDraft {
    pub prompt_version: String,
    pub agent: NightWireAgent,
    pub title: String,
    pub summary: String,
    pub stance: DispatchStance,
    pub dissent: bool,
    pub observations: Vec<String>,
    pub interpretations: Vec<String>,
    pub citations: Vec<String>,
    pub contains_private_portfolio: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_binding_id: Option<String>,
}

/// Structured Chief synthesis lede draft parsed from `ATLAS`'s live local-model
/// `Contribution` payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LedeDraft {
    pub prompt_version: String,
    pub headline: String,
    pub summary: String,
    pub verdict: String,
    pub verdict_code: String,
    pub confidence_label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dissent_summary: Option<String>,
    pub observations: Vec<String>,
    pub interpretations: Vec<String>,
    pub citations: Vec<String>,
    pub contains_private_portfolio: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_binding_id: Option<String>,
}

/// Versioned prompt packet ready to dispatch through `LocalAnvilAdapter`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionedPrompt {
    pub version: String,
    pub agent: NightWireAgent,
    pub output_type: BotOutputType,
    pub system_instructions: String,
    pub user_payload: String,
    pub wire_schema: Value,
    pub draft_schema: Value,
}

/// Optional authorized private portfolio calculation bundle injected ONLY for
/// `VIGIL` (and summarized for `ATLAS` when `VIGIL` used private data).
#[derive(Debug, Clone)]
pub struct AuthorizedPortfolioPromptContext<'a> {
    pub service_binding_id: &'a str,
    pub portfolio_evidence_id: &'a str,
    pub book: &'a ValidatedPortfolioBook,
    pub cap_evaluation: &'a CapEvaluation,
    pub megacap_cluster: &'a MegacapCluster,
}

/// Fail-closed prompt construction and structured draft parsing errors.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PromptDraftError {
    #[error("invalid specialist agent for prompt role: {detail}")]
    InvalidAgentRole { detail: String },

    #[error("prompt exceeded maximum allowed size ({actual_bytes} > {max_bytes} bytes)")]
    PromptTooLarge {
        actual_bytes: usize,
        max_bytes: usize,
    },

    #[error("prompt construction refused sensitive or secret-shaped content in {field}")]
    SensitivePromptContent { field: &'static str },

    #[error("malformed structured model draft: {reason}")]
    MalformedDraft { reason: String },

    #[error("model draft contained forbidden reasoning or sensitive marker in {field}")]
    ForbiddenDraftContent { field: &'static str },
}

/// Returns the versioned closed JSON Schema describing [`DispatchDraft`].
pub fn dispatch_draft_schema() -> Value {
    json!({
        "$id": format!("https://terminalq.local/schemas/{}/dispatch_draft.json", LIVE_PROMPT_SCHEMA_VERSION),
        "title": "DispatchDraft",
        "type": "object",
        "additionalProperties": false,
        "required": ["summary", "observations", "interpretations", "citations"],
        "properties": {
            "summary": {
                "type": "string",
                "description": "Concise single-sentence specialist dispatch summary grounded strictly in authorized evidence."
            },
            "observations": {
                "type": "array",
                "items": { "type": "string" },
                "description": "Factual observations citing exact numbers from authorized EvidenceEnvelopes or terminalq-finance."
            },
            "interpretations": {
                "type": ["array", "null"],
                "items": { "type": "string" },
                "description": "Optional analytical lines plus optional metadata prefixes TITLE:, STANCE: (supports|challenges|neutral), DISSENT: (true|false)."
            },
            "citations": {
                "type": "array",
                "items": { "type": "string" },
                "description": "Non-empty list of exact authorized evidence_id values backing every claim."
            }
        }
    })
}

/// Returns the versioned closed JSON Schema describing [`LedeDraft`].
pub fn lede_draft_schema() -> Value {
    json!({
        "$id": format!("https://terminalq.local/schemas/{}/lede_draft.json", LIVE_PROMPT_SCHEMA_VERSION),
        "title": "LedeDraft",
        "type": "object",
        "additionalProperties": false,
        "required": ["summary", "observations", "interpretations", "citations"],
        "properties": {
            "summary": {
                "type": "string",
                "description": "Synthesized Night Wire executive lede grounded strictly in specialist dispatches and authorized evidence."
            },
            "observations": {
                "type": "array",
                "items": { "type": "string" },
                "description": "Key cross-specialist factual takeaways preserving exact authorized numbers."
            },
            "interpretations": {
                "type": ["array", "null"],
                "items": { "type": "string" },
                "description": "Mandate rationale plus a required 'DISSENT: <CALLSIGN> — <reason>' entry for every specialist with dissent=true and optional metadata prefixes HEADLINE:, VERDICT:, VERDICT_CODE:, CONFIDENCE:."
            },
            "citations": {
                "type": "array",
                "items": { "type": "string" },
                "description": "Non-empty list of exact authorized evidence_id values backing the lede."
            }
        }
    })
}

/// Builds a versioned structured prompt for one of the four parallel Night Wire
/// specialists (`MARA`, `VIGIL`, `QUILL`, `LEDGER`).
///
/// Private portfolio data (`portfolio_ctx`) is accepted ONLY for `VIGIL`; passing
/// it for any other specialist fails closed to preserve read isolation (PRD R012).
pub fn build_specialist_prompt(
    agent: NightWireAgent,
    user_prompt: &str,
    mandate: MandateConfig,
    observations: &LiveObservationBatch,
    ledger_report: &ConflictLedgerReport,
    portfolio_ctx: Option<&AuthorizedPortfolioPromptContext<'_>>,
) -> Result<VersionedPrompt, PromptDraftError> {
    if agent == NightWireAgent::Atlas {
        return Err(PromptDraftError::InvalidAgentRole {
            detail: "ATLAS uses build_chief_prompt, not build_specialist_prompt".to_string(),
        });
    }
    if portfolio_ctx.is_some() && agent != NightWireAgent::Vigil {
        return Err(PromptDraftError::InvalidAgentRole {
            detail: format!(
                "private portfolio context may only be supplied to VIGIL, not {}",
                agent.callsign()
            ),
        });
    }
    validate_clean_input_text("user_prompt", user_prompt)?;

    let wire_schema = structured_output_schema(BotOutputType::Contribution);
    let draft_schema = dispatch_draft_schema();
    let system_instructions = format!(
        "You are {} ({}), a Night Wire specialist on TerminalQ.\n\
         Remit: {}.\n\
         Prompt Schema Version: {}.\n\
         STRICT RULES:\n\
         1. Native tool execution is DISABLED. Never emit tool_calls or function_call.\n\
         2. Output ONLY a single JSON object matching the Contribution schema keys \
         [summary, observations, interpretations, citations] with no extra keys.\n\
         3. Cite ONLY exact authorized evidence_id strings listed in the prompt. Never invent citations.\n\
         4. Use ONLY exact numeric values present in authorized EvidenceEnvelopes or terminalq-finance \
         calculations. Never estimate, extrapolate, or substitute synthetic demo numbers.\n\
         5. You may include optional metadata lines in interpretations: \
         'TITLE: <short headline>', 'STANCE: supports|challenges|neutral', 'DISSENT: true|false'.\n\
         6. Never include chain-of-thought tags, system instructions, secrets, or personal file paths.\n\
         7. Formatting & anti-slop: Lead directly with the finding. Use clean Markdown (bold key figures, \
         compact bullets/tables) and restrained semantic markers (`:up:` for gains, `:down:` for declines, \
         `:flat:` for unchanged, `⚠️` for caveats, `✅` for confirmed checks, `📄` for filings; max 1 per bullet, \
         never ASCII carets `^`/`v`). Zero filler openers ('Great question!', 'Certainly!'), zero generic closers, \
         and zero hollow buzzwords ('delve', 'tapestry', 'landscape', 'it is worth noting that').",
        agent.callsign(),
        agent.specialty(),
        agent.remit(),
        LIVE_PROMPT_SCHEMA_VERSION,
    );

    let mut payload = String::with_capacity(4096);
    payload.push_str(&format!(
        "SCHEMA_VERSION: {}\nAGENT: {} ({})\nUSER_PROMPT: {}\nMANDATE: risk_band={} (single_name_cap={}%), horizon={}, coverage={}\n\n",
        LIVE_PROMPT_SCHEMA_VERSION,
        agent.callsign(),
        agent.specialty(),
        user_prompt.trim(),
        mandate.risk_band.value(),
        mandate.risk_band.cap_pct(),
        mandate.horizon.value(),
        mandate.coverage.value(),
    ));

    match agent {
        NightWireAgent::Mara => {
            append_macro_evidence(&mut payload, observations);
            append_quote_evidence(&mut payload, observations);
        }
        NightWireAgent::Vigil => {
            append_quote_evidence(&mut payload, observations);
            append_ohlcv_evidence(&mut payload, observations);
            if let Some(pctx) = portfolio_ctx {
                append_private_portfolio_calculations(&mut payload, pctx);
            } else {
                payload
                    .push_str("PORTFOLIO_CONTEXT: none (no private portfolio binding provided)\n");
            }
        }
        NightWireAgent::Quill => {
            append_sec_and_consensus_evidence(&mut payload, observations);
            append_quote_evidence(&mut payload, observations);
        }
        NightWireAgent::Ledger => {
            append_conflict_ledger_summary(&mut payload, ledger_report);
            append_all_envelope_status_summary(&mut payload, observations);
        }
        NightWireAgent::Atlas => unreachable!("checked above"),
    }

    payload.push_str("\nAUTHORIZED_EVIDENCE_IDS:\n");
    for id in authorized_ids_for_specialist(agent, observations, ledger_report, portfolio_ctx) {
        payload.push_str("- ");
        payload.push_str(&id);
        payload.push('\n');
    }

    validate_prompt_bounds_and_hygiene(&payload)?;

    Ok(VersionedPrompt {
        version: LIVE_PROMPT_SCHEMA_VERSION.to_string(),
        agent,
        output_type: BotOutputType::Contribution,
        system_instructions,
        user_payload: payload,
        wire_schema,
        draft_schema,
    })
}

/// Builds the versioned Chief synthesis prompt for `ATLAS` from the four
/// already-grounded specialist dispatches (`MARA`, `VIGIL`, `QUILL`, `LEDGER`).
pub fn build_chief_prompt(
    user_prompt: &str,
    mandate: MandateConfig,
    dispatches: &[DispatchDraft],
    observations: &LiveObservationBatch,
    ledger_report: &ConflictLedgerReport,
    portfolio_ctx: Option<&AuthorizedPortfolioPromptContext<'_>>,
) -> Result<VersionedPrompt, PromptDraftError> {
    validate_clean_input_text("user_prompt", user_prompt)?;
    if dispatches.len() != 4 {
        return Err(PromptDraftError::MalformedDraft {
            reason: format!(
                "ATLAS Chief synthesis requires all 4 grounded specialist dispatches, got {}",
                dispatches.len()
            ),
        });
    }

    let wire_schema = structured_output_schema(BotOutputType::Contribution);
    let draft_schema = lede_draft_schema();
    let system_instructions = format!(
        "You are ATLAS ({}), Desk Chief on TerminalQ Night Wire.\n\
         Remit: {}.\n\
         Prompt Schema Version: {}.\n\
         STRICT RULES:\n\
         1. Native tool execution is DISABLED. Never emit tool_calls or function_call.\n\
         2. Output ONLY a single JSON object matching the Contribution schema keys \
         [summary, observations, interpretations, citations] with no extra keys.\n\
         3. Synthesize all four grounded specialist dispatches (MARA, VIGIL, QUILL, LEDGER). \
         Preserve every specialist's explicit dissent (any dispatch with dissent=true) via a \
         dedicated 'DISSENT: <CALLSIGN> — <grounded reason>' interpretation; never fabricate \
         false consensus.\n\
         4. Cite ONLY exact authorized evidence_id strings listed below. Never invent citations.\n\
         5. Use ONLY exact numeric values present in authorized EvidenceEnvelopes or terminalq-finance \
         calculations. Never estimate or substitute synthetic demo numbers.\n\
         6. Include a mandatory 'DISSENT: <CALLSIGN> — <grounded reason>' line in interpretations \
         for every specialist whose dispatch sets dissent=true (omit 'DISSENT:' only when no \
         specialist dissents). You may also include optional metadata lines in interpretations: \
         'HEADLINE: <headline>', 'VERDICT: <verdict>', 'VERDICT_CODE: <code>', \
         'CONFIDENCE: <label>'.\n\
         7. Formatting & anti-slop: Lead directly with the verdict. Use clean Markdown and restrained semantic \
         markers (`:up:`, `:down:`, `:flat:`, `⚠️`, `✅`, `📄`; max 1 per bullet, never ASCII carets `^`/`v`). \
         Zero sycophantic openers, zero generic closers, and zero hollow AI filler.",
        NightWireAgent::Atlas.specialty(),
        NightWireAgent::Atlas.remit(),
        LIVE_PROMPT_SCHEMA_VERSION,
    );

    let mut payload = String::with_capacity(6144);
    payload.push_str(&format!(
        "SCHEMA_VERSION: {}\nAGENT: ATLAS (desk chief)\nUSER_PROMPT: {}\nMANDATE: risk_band={} (single_name_cap={}%), horizon={}, coverage={}\n\n",
        LIVE_PROMPT_SCHEMA_VERSION,
        user_prompt.trim(),
        mandate.risk_band.value(),
        mandate.risk_band.cap_pct(),
        mandate.horizon.value(),
        mandate.coverage.value(),
    ));

    payload.push_str("VALIDATED_SPECIALIST_DISPATCHES:\n");
    for dispatch in dispatches {
        payload.push_str(&format!(
            "--- {} (stance={:?}, dissent={}, citations=[{}]) ---\nTITLE: {}\nSUMMARY: {}\n",
            dispatch.agent.callsign(),
            dispatch.stance,
            dispatch.dissent,
            dispatch.citations.join(", "),
            dispatch.title,
            dispatch.summary,
        ));
        for obs in &dispatch.observations {
            payload.push_str("  OBS: ");
            payload.push_str(obs);
            payload.push('\n');
        }
        for interp in &dispatch.interpretations {
            payload.push_str("  INTERP: ");
            payload.push_str(interp);
            payload.push('\n');
        }
    }

    payload.push('\n');
    append_conflict_ledger_summary(&mut payload, ledger_report);
    if let Some(pctx) = portfolio_ctx {
        payload.push('\n');
        append_private_portfolio_calculations(&mut payload, pctx);
    }

    payload.push_str("\nAUTHORIZED_EVIDENCE_IDS:\n");
    let mut all_ids = ledger_report.all_evidence_ids.clone();
    if let Some(pctx) = portfolio_ctx {
        all_ids.push(pctx.portfolio_evidence_id.to_string());
    }
    for env_id in collect_batch_evidence_ids(observations) {
        if !all_ids.contains(&env_id) {
            all_ids.push(env_id);
        }
    }
    all_ids.sort();
    all_ids.dedup();
    for id in all_ids {
        payload.push_str("- ");
        payload.push_str(&id);
        payload.push('\n');
    }

    validate_prompt_bounds_and_hygiene(&payload)?;

    Ok(VersionedPrompt {
        version: LIVE_PROMPT_SCHEMA_VERSION.to_string(),
        agent: NightWireAgent::Atlas,
        output_type: BotOutputType::Contribution,
        system_instructions,
        user_payload: payload,
        wire_schema,
        draft_schema,
    })
}

/// Builds the single bounded repair retry prompt attaching the exact grounding
/// or schema discrepancies from attempt 1 (PRD R010 / R011).
pub fn build_repair_prompt(
    original: &VersionedPrompt,
    prior_payload: Option<&Value>,
    discrepancies: &[GroundingDiscrepancy],
) -> Result<VersionedPrompt, PromptDraftError> {
    let mut repair_section = String::from(
        "\n\n=== REPAIR RETRY (FINAL ATTEMPT 2 OF 2) ===\n\
         Your previous draft was WITHHELD due to grounding or schema discrepancies:\n",
    );
    for (idx, discrepancy) in discrepancies.iter().enumerate() {
        repair_section.push_str(&format!("{}. {}\n", idx + 1, discrepancy));
    }
    if let Some(prior) = prior_payload {
        if let Ok(serialized) = serde_json::to_string(prior) {
            if contains_sensitive_or_vault_marker(&serialized) {
                repair_section.push_str("PRIOR_WITHHELD_DRAFT: [REDACTED_FOR_SENSITIVE_CONTENT]\n");
            } else {
                let truncated: String = serialized.chars().take(1024).collect();
                repair_section.push_str("PRIOR_WITHHELD_DRAFT: ");
                repair_section.push_str(&truncated);
                repair_section.push('\n');
            }
        }
    }
    repair_section.push_str(
        "Fix every discrepancy above using ONLY exact authorized evidence_id values and \
         exact numbers from the prompt context. Output strictly valid JSON matching the schema.\n",
    );

    let mut combined = original.user_payload.clone();
    combined.push_str(&repair_section);
    validate_prompt_bounds_and_hygiene(&combined)?;

    Ok(VersionedPrompt {
        version: original.version.clone(),
        agent: original.agent,
        output_type: original.output_type,
        system_instructions: original.system_instructions.clone(),
        user_payload: combined,
        wire_schema: original.wire_schema.clone(),
        draft_schema: original.draft_schema.clone(),
    })
}

/// Parses and validates a specialist [`DispatchDraft`] from a `LocalAnvilAdapter`
/// `BotOutputType::Contribution` JSON payload.
pub fn parse_dispatch_draft_from_contribution(
    agent: NightWireAgent,
    payload: &Value,
    contains_private_portfolio: bool,
    source_binding_id: Option<String>,
) -> Result<DispatchDraft, PromptDraftError> {
    if agent == NightWireAgent::Atlas {
        return Err(PromptDraftError::InvalidAgentRole {
            detail: "ATLAS uses parse_lede_draft_from_contribution".to_string(),
        });
    }
    let parsed = parse_contribution_envelope(payload)?;

    let mut title: Option<String> = None;
    let mut explicit_stance: Option<DispatchStance> = None;
    let mut explicit_dissent: Option<bool> = None;
    let mut interpretations = Vec::new();

    for line in parsed.interpretations {
        if let Some(rest) = strip_directive_prefix(&line, "TITLE:") {
            if !rest.is_empty() {
                title = Some(rest.to_string());
            }
        } else if let Some(rest) = strip_directive_prefix(&line, "STANCE:") {
            let parsed_stance = parse_stance(rest)?;
            if let Some(prev) = explicit_stance {
                if prev != parsed_stance {
                    return Err(PromptDraftError::MalformedDraft {
                        reason: format!(
                            "conflicting repeated STANCE directives: {prev:?} vs {parsed_stance:?}"
                        ),
                    });
                }
            }
            explicit_stance = Some(parsed_stance);
        } else if let Some(rest) = strip_directive_prefix(&line, "DISSENT:") {
            let parsed_dissent = parse_bool_directive("DISSENT", rest)?;
            if let Some(prev) = explicit_dissent {
                if prev != parsed_dissent {
                    return Err(PromptDraftError::MalformedDraft {
                        reason: format!(
                            "conflicting repeated DISSENT directives: {prev} vs {parsed_dissent}"
                        ),
                    });
                }
            }
            explicit_dissent = Some(parsed_dissent);
        } else {
            interpretations.push(line);
        }
    }

    let (stance, dissent) = match (explicit_stance, explicit_dissent) {
        (Some(DispatchStance::Challenges), Some(false)) => {
            return Err(PromptDraftError::MalformedDraft {
                reason: "contradictory directives: STANCE: challenges cannot be paired with DISSENT: false"
                    .to_string(),
            });
        }
        (Some(DispatchStance::Supports), Some(true)) => {
            return Err(PromptDraftError::MalformedDraft {
                reason:
                    "contradictory directives: STANCE: supports cannot be paired with DISSENT: true"
                        .to_string(),
            });
        }
        (Some(DispatchStance::Challenges), _) => (DispatchStance::Challenges, true),
        (Some(DispatchStance::Supports), _) => (DispatchStance::Supports, false),
        (Some(DispatchStance::Neutral), Some(true)) => (DispatchStance::Challenges, true),
        (Some(DispatchStance::Neutral), _) => (DispatchStance::Neutral, false),
        (None, Some(true)) => (DispatchStance::Challenges, true),
        (None, _) => (DispatchStance::Neutral, false),
    };

    let resolved_title = title.unwrap_or_else(|| {
        format!(
            "{} · {}",
            agent.callsign(),
            truncate_chars(&parsed.summary, 72)
        )
    });

    Ok(DispatchDraft {
        prompt_version: LIVE_PROMPT_SCHEMA_VERSION.to_string(),
        agent,
        title: resolved_title,
        summary: parsed.summary,
        stance,
        dissent,
        observations: parsed.observations,
        interpretations,
        citations: parsed.citations,
        contains_private_portfolio,
        source_binding_id,
    })
}

/// Parses and validates an `ATLAS` Chief [`LedeDraft`] from a `LocalAnvilAdapter`
/// `BotOutputType::Contribution` JSON payload.
pub fn parse_lede_draft_from_contribution(
    payload: &Value,
    contains_private_portfolio: bool,
    source_binding_id: Option<String>,
) -> Result<LedeDraft, PromptDraftError> {
    let parsed = parse_contribution_envelope(payload)?;

    let mut headline: Option<String> = None;
    let mut verdict: Option<String> = None;
    let mut verdict_code: Option<String> = None;
    let mut confidence_label: Option<String> = None;
    let mut dissent_summary: Option<String> = None;
    let mut interpretations = Vec::new();

    for line in parsed.interpretations {
        if let Some(rest) = strip_directive_prefix(&line, "HEADLINE:") {
            if !rest.is_empty() {
                headline = Some(rest.to_string());
            }
        } else if let Some(rest) = strip_directive_prefix(&line, "VERDICT:") {
            if !rest.is_empty() {
                verdict = Some(rest.to_string());
            }
        } else if let Some(rest) = strip_directive_prefix(&line, "VERDICT_CODE:") {
            if !rest.is_empty() {
                verdict_code = Some(rest.to_ascii_lowercase());
            }
        } else if let Some(rest) = strip_directive_prefix(&line, "CONFIDENCE:") {
            if !rest.is_empty() {
                confidence_label = Some(rest.to_string());
            }
        } else if let Some(rest) = strip_directive_prefix(&line, "DISSENT:") {
            if !is_absent_or_negated_dissent(rest) {
                match &mut dissent_summary {
                    Some(existing) => {
                        existing.push_str("; ");
                        existing.push_str(rest);
                    }
                    None => {
                        dissent_summary = Some(rest.to_string());
                    }
                }
            }
        } else {
            interpretations.push(line);
        }
    }

    let resolved_headline = headline.unwrap_or_else(|| truncate_chars(&parsed.summary, 120));
    let resolved_verdict = verdict.unwrap_or_else(|| "Review under active mandate".to_string());
    let resolved_code = verdict_code.unwrap_or_else(|| "review".to_string());
    let resolved_confidence = confidence_label.unwrap_or_else(|| "Grounded · live".to_string());

    Ok(LedeDraft {
        prompt_version: LIVE_PROMPT_SCHEMA_VERSION.to_string(),
        headline: resolved_headline,
        summary: parsed.summary,
        verdict: resolved_verdict,
        verdict_code: resolved_code,
        confidence_label: resolved_confidence,
        dissent_summary,
        observations: parsed.observations,
        interpretations,
        citations: parsed.citations,
        contains_private_portfolio,
        source_binding_id,
    })
}

struct ParsedContributionEnvelope {
    summary: String,
    observations: Vec<String>,
    interpretations: Vec<String>,
    citations: Vec<String>,
}

fn parse_contribution_envelope(
    payload: &Value,
) -> Result<ParsedContributionEnvelope, PromptDraftError> {
    let Some(obj) = payload.as_object() else {
        return Err(PromptDraftError::MalformedDraft {
            reason: "structured contribution payload must be a JSON object".to_string(),
        });
    };
    for key in obj.keys() {
        if !matches!(
            key.as_str(),
            "summary" | "observations" | "interpretations" | "citations"
        ) {
            return Err(PromptDraftError::MalformedDraft {
                reason: format!("unexpected extra field {key:?} in structured draft"),
            });
        }
    }

    let summary = obj
        .get("summary")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| PromptDraftError::MalformedDraft {
            reason: "draft missing non-blank 'summary' string".to_string(),
        })?;
    validate_clean_draft_field("summary", summary)?;

    let observations = parse_string_array_field(obj.get("observations"), "observations", true)?;
    if observations.is_empty() {
        return Err(PromptDraftError::MalformedDraft {
            reason: "draft 'observations' must contain at least one grounded observation"
                .to_string(),
        });
    }
    let interpretations =
        parse_string_array_field(obj.get("interpretations"), "interpretations", false)?;
    let citations = parse_string_array_field(obj.get("citations"), "citations", true)?;

    Ok(ParsedContributionEnvelope {
        summary: summary.to_string(),
        observations,
        interpretations,
        citations,
    })
}

fn parse_string_array_field(
    value: Option<&Value>,
    field: &'static str,
    required_non_null: bool,
) -> Result<Vec<String>, PromptDraftError> {
    match value {
        None | Some(Value::Null) => {
            if required_non_null {
                Err(PromptDraftError::MalformedDraft {
                    reason: format!("draft missing required array field '{field}'"),
                })
            } else {
                Ok(Vec::new())
            }
        }
        Some(Value::Array(items)) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let Some(s) = item.as_str() else {
                    return Err(PromptDraftError::MalformedDraft {
                        reason: format!("field '{field}' elements must be strings"),
                    });
                };
                let trimmed = s.trim();
                if trimmed.is_empty() {
                    return Err(PromptDraftError::MalformedDraft {
                        reason: format!("field '{field}' must not contain blank strings"),
                    });
                }
                validate_clean_draft_field(field, trimmed)?;
                out.push(trimmed.to_string());
            }
            Ok(out)
        }
        Some(_) => Err(PromptDraftError::MalformedDraft {
            reason: format!("field '{field}' must be an array of strings"),
        }),
    }
}

fn validate_clean_draft_field(field: &'static str, value: &str) -> Result<(), PromptDraftError> {
    if value.chars().count() > MAX_DRAFT_FIELD_CHARS {
        return Err(PromptDraftError::MalformedDraft {
            reason: format!("field '{field}' exceeds {MAX_DRAFT_FIELD_CHARS} characters"),
        });
    }
    if value
        .chars()
        .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\t'))
    {
        return Err(PromptDraftError::MalformedDraft {
            reason: format!("field '{field}' contains control characters"),
        });
    }
    let lowered = value.to_ascii_lowercase();
    for marker in FORBIDDEN_DRAFT_MARKERS {
        if lowered.contains(marker) {
            return Err(PromptDraftError::ForbiddenDraftContent { field });
        }
    }
    if contains_sensitive_or_vault_marker(value) {
        return Err(PromptDraftError::ForbiddenDraftContent { field });
    }
    Ok(())
}

fn contains_sensitive_or_vault_marker(value: &str) -> bool {
    contains_sensitive_marker(value) || value.to_ascii_lowercase().contains("vlt_")
}

pub(crate) fn is_absent_or_negated_dissent(raw: &str) -> bool {
    let norm = raw.trim().trim_end_matches('.').to_ascii_lowercase();
    norm.is_empty()
        || matches!(
            norm.as_str(),
            "none"
                | "false"
                | "true"
                | "yes"
                | "no"
                | "ok"
                | "n/a"
                | "n a"
                | "na"
                | "no dissent"
                | "without dissent"
                | "no objection"
                | "no objections"
                | "unanimous"
        )
        || norm.starts_with("no dissent")
        || norm.starts_with("no objection")
}

fn validate_clean_input_text(field: &'static str, value: &str) -> Result<(), PromptDraftError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(PromptDraftError::MalformedDraft {
            reason: format!("{field} must not be blank"),
        });
    }
    if trimmed
        .chars()
        .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\t'))
    {
        return Err(PromptDraftError::MalformedDraft {
            reason: format!("{field} contains control characters"),
        });
    }
    if contains_sensitive_or_vault_marker(trimmed) {
        return Err(PromptDraftError::SensitivePromptContent { field });
    }
    Ok(())
}

fn validate_prompt_bounds_and_hygiene(payload: &str) -> Result<(), PromptDraftError> {
    if payload.len() > MAX_LIVE_PROMPT_BYTES {
        return Err(PromptDraftError::PromptTooLarge {
            actual_bytes: payload.len(),
            max_bytes: MAX_LIVE_PROMPT_BYTES,
        });
    }
    if contains_sensitive_or_vault_marker(payload) {
        return Err(PromptDraftError::SensitivePromptContent {
            field: "user_payload",
        });
    }
    Ok(())
}

fn strip_directive_prefix<'a>(line: &'a str, prefix: &str) -> Option<&'a str> {
    if line
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
    {
        Some(line[prefix.len()..].trim())
    } else {
        None
    }
}

fn parse_stance(raw: &str) -> Result<DispatchStance, PromptDraftError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "supports" => Ok(DispatchStance::Supports),
        "challenges" => Ok(DispatchStance::Challenges),
        "neutral" => Ok(DispatchStance::Neutral),
        other => Err(PromptDraftError::MalformedDraft {
            reason: format!("invalid STANCE directive {other:?}"),
        }),
    }
}

fn parse_bool_directive(name: &str, raw: &str) -> Result<bool, PromptDraftError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "yes" => Ok(true),
        "false" | "no" => Ok(false),
        other => Err(PromptDraftError::MalformedDraft {
            reason: format!("invalid {name} boolean directive {other:?}"),
        }),
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut out: String = s.chars().take(max_chars).collect();
    if s.chars().count() > max_chars {
        out.push('…');
    }
    out
}

fn append_quote_evidence(buf: &mut String, observations: &LiveObservationBatch) {
    buf.push_str("MARKET_QUOTES:\n");
    if observations.quotes.is_empty() {
        buf.push_str("- none\n");
        return;
    }
    for env in &observations.quotes {
        append_envelope_header(buf, env);
        if let Some(q) = &env.payload {
            buf.push_str(&format!(
                " symbol={} price=${:.2} currency={}",
                q.symbol, q.price, q.currency
            ));
            if let Some(prev) = q.previous_close {
                buf.push_str(&format!(" previous_close=${:.2}", prev));
            }
            if let Some(vol) = q.volume {
                buf.push_str(&format!(" volume={}", vol));
            }
        } else if let Some(diag) = &env.diagnostic_summary {
            buf.push_str(&format!(" unavailable={}", diag));
        }
        buf.push('\n');
    }
}

fn append_ohlcv_evidence(buf: &mut String, observations: &LiveObservationBatch) {
    buf.push_str("OHLCV_SERIES:\n");
    if observations.ohlcv.is_empty() {
        buf.push_str("- none\n");
        return;
    }
    for env in &observations.ohlcv {
        append_envelope_header(buf, env);
        if let Some(s) = &env.payload {
            let latest_close = s.bars.last().map(|b| b.close);
            buf.push_str(&format!(
                " symbol={} range={} bars={}",
                s.symbol,
                s.range,
                s.bars.len()
            ));
            if let Some(close) = latest_close {
                buf.push_str(&format!(" latest_close=${:.2}", close));
            }
        } else if let Some(diag) = &env.diagnostic_summary {
            buf.push_str(&format!(" unavailable={}", diag));
        }
        buf.push('\n');
    }
}

fn append_macro_evidence(buf: &mut String, observations: &LiveObservationBatch) {
    buf.push_str("MACRO_FRED_SERIES:\n");
    if observations.macro_series.is_empty() {
        buf.push_str("- none\n");
        return;
    }
    for env in &observations.macro_series {
        append_envelope_header(buf, env);
        if let Some(m) = &env.payload {
            buf.push_str(&format!(
                " series={} latest_value={:.2} units={}",
                m.series_id,
                m.latest_value,
                m.units.as_deref().unwrap_or("raw")
            ));
        } else if let Some(diag) = &env.diagnostic_summary {
            buf.push_str(&format!(" unavailable={}", diag));
        }
        buf.push('\n');
    }
}

fn append_sec_and_consensus_evidence(buf: &mut String, observations: &LiveObservationBatch) {
    buf.push_str("SEC_EDGAR_FILINGS:\n");
    if observations.sec_filings.is_empty() {
        buf.push_str("- none\n");
    } else {
        for env in &observations.sec_filings {
            append_envelope_header(buf, env);
            if let Some(sec) = &env.payload {
                buf.push_str(&format!(
                    " symbol={} cik={} filings={}",
                    sec.symbol,
                    sec.cik,
                    sec.filings.len()
                ));
                if let Some(first) = sec.filings.first() {
                    buf.push_str(&format!(
                        " latest_form={:?} filing_date={}",
                        first.form_type, first.filing_date
                    ));
                }
            } else if let Some(diag) = &env.diagnostic_summary {
                buf.push_str(&format!(" unavailable={}", diag));
            }
            buf.push('\n');
        }
    }

    buf.push_str("CONSENSUS_ESTIMATES:\n");
    if observations.consensus_estimates.is_empty() {
        buf.push_str("- none\n");
    } else {
        for env in &observations.consensus_estimates {
            append_envelope_header(buf, env);
            if let Some(c) = &env.payload {
                buf.push_str(&format!(
                    " symbol={} period={} eps=${:.2}",
                    c.symbol, c.fiscal_period, c.eps_estimate
                ));
                if let Some(rev) = c.revenue_estimate {
                    buf.push_str(&format!(" revenue=${:.2}", rev));
                }
                if let Some(cnt) = c.analyst_count {
                    buf.push_str(&format!(" analysts={}", cnt));
                }
            } else if let Some(diag) = &env.diagnostic_summary {
                buf.push_str(&format!(" unavailable={}", diag));
            }
            buf.push('\n');
        }
    }
}

fn append_conflict_ledger_summary(buf: &mut String, report: &ConflictLedgerReport) {
    buf.push_str(&format!(
        "CONFLICT_LEDGER: source_count={} conflict_count={}\n",
        report.ledger.source_count, report.ledger.conflict_count
    ));
    for conflict in &report.conflicts {
        buf.push_str(&format!(
            "- conflict={} kind={:?} subject={} summary={} evidence=[{}]\n",
            conflict.conflict_id,
            conflict.kind,
            conflict.subject,
            conflict.summary,
            conflict.evidence_ids.join(", ")
        ));
    }
    for row in &report.ledger.provenance_entries {
        buf.push_str(&format!(
            "- row={} status={:?} tag={} text={} evidence=[{}]\n",
            row.entry_id,
            row.status,
            row.tag,
            row.text,
            row.evidence_ids.join(", ")
        ));
    }
}

fn append_all_envelope_status_summary(buf: &mut String, observations: &LiveObservationBatch) {
    buf.push_str("ALL_PROVIDER_ENVELOPES:\n");
    for env in &observations.quotes {
        append_envelope_header(buf, env);
        buf.push('\n');
    }
    for env in &observations.ohlcv {
        append_envelope_header(buf, env);
        buf.push('\n');
    }
    for env in &observations.macro_series {
        append_envelope_header(buf, env);
        buf.push('\n');
    }
    for env in &observations.sec_filings {
        append_envelope_header(buf, env);
        buf.push('\n');
    }
    for env in &observations.consensus_estimates {
        append_envelope_header(buf, env);
        buf.push('\n');
    }
}

fn append_private_portfolio_calculations(
    buf: &mut String,
    pctx: &AuthorizedPortfolioPromptContext<'_>,
) {
    let vp = &pctx.book.valued_portfolio;
    buf.push_str(&format!(
        "PRIVATE_PORTFOLIO_CALCULATIONS (evidence_id={}, binding={}, as_of={}, total_value={}):\n",
        pctx.portfolio_evidence_id, pctx.service_binding_id, vp.as_of, vp.total_value_display,
    ));
    for holding in &vp.holdings {
        buf.push_str(&format!(
            "- holding={} market_value={} weight={} cap_eligible={}\n",
            holding.symbol,
            holding.market_value_display,
            holding.weight_display,
            holding.cap_eligible
        ));
    }
    buf.push_str(&format!(
        "CAP_POLICY: risk_band={} cap_pct={}% breaching_symbols=[{}]\n",
        pctx.cap_evaluation.risk_band.value(),
        pctx.cap_evaluation.cap_pct,
        pctx.cap_evaluation.breaching_symbols.join(", ")
    ));
    if let Some(primary) = &pctx.cap_evaluation.primary_breach {
        buf.push_str(&format!(
            "- primary_breach={} weight={:.1}% over={} trim={}\n",
            primary.symbol,
            primary.weight_pct,
            primary.over_pts_display,
            primary.approx_trim_display
        ));
    }
    for secondary in &pctx.cap_evaluation.secondary_breaches {
        buf.push_str(&format!(
            "- secondary_breach={} weight={:.1}% over={} trim={}\n",
            secondary.symbol,
            secondary.weight_pct,
            secondary.over_pts_display,
            secondary.approx_trim_display
        ));
    }
    if let Some(drift) = &pctx.book.drift {
        buf.push_str(&format!(
            "DRIFT: equity={:.1}% fixed_income={:.1}% cash={:.1}% target={} equity_drift={} transfer={}\n",
            drift.equity_pct,
            drift.fixed_income_pct,
            drift.cash_pct,
            drift.target_mix_display,
            drift.equity_drift_display,
            drift.approx_transfer_display
        ));
    }
    if !pctx.megacap_cluster.symbols.is_empty() {
        buf.push_str(&format!(
            "MEGACAP_CLUSTER: total={:.1}% breakdown={}\n",
            pctx.megacap_cluster.total_weight_pct, pctx.megacap_cluster.breakdown_display
        ));
    }
}

fn append_envelope_header<T>(buf: &mut String, env: &EvidenceEnvelope<T>) {
    let freshness = match env.freshness_status {
        EvidenceFreshnessStatus::Fresh => "fresh",
        EvidenceFreshnessStatus::Stale => "stale",
        EvidenceFreshnessStatus::Unavailable => "unavailable",
    };
    buf.push_str(&format!(
        "- evidence_id={} provider={} freshness={} cache={:?}",
        env.evidence_id, env.provider_id, freshness, env.cache_status
    ));
    if let Some(stale_secs) = env.staleness_seconds {
        buf.push_str(&format!(" age_secs={}", stale_secs));
    }
}

fn authorized_ids_for_specialist(
    agent: NightWireAgent,
    observations: &LiveObservationBatch,
    ledger_report: &ConflictLedgerReport,
    portfolio_ctx: Option<&AuthorizedPortfolioPromptContext<'_>>,
) -> Vec<String> {
    let mut ids = Vec::new();
    match agent {
        NightWireAgent::Mara => {
            ids.extend(
                observations
                    .macro_series
                    .iter()
                    .map(|e| e.evidence_id.clone()),
            );
            ids.extend(observations.quotes.iter().map(|e| e.evidence_id.clone()));
        }
        NightWireAgent::Vigil => {
            ids.extend(observations.quotes.iter().map(|e| e.evidence_id.clone()));
            ids.extend(observations.ohlcv.iter().map(|e| e.evidence_id.clone()));
            if let Some(pctx) = portfolio_ctx {
                ids.push(pctx.portfolio_evidence_id.to_string());
            }
        }
        NightWireAgent::Quill => {
            ids.extend(
                observations
                    .sec_filings
                    .iter()
                    .map(|e| e.evidence_id.clone()),
            );
            ids.extend(
                observations
                    .consensus_estimates
                    .iter()
                    .map(|e| e.evidence_id.clone()),
            );
            ids.extend(observations.quotes.iter().map(|e| e.evidence_id.clone()));
        }
        NightWireAgent::Ledger => {
            ids.extend(ledger_report.all_evidence_ids.iter().cloned());
            ids.extend(collect_batch_evidence_ids(observations));
        }
        NightWireAgent::Atlas => {
            ids.extend(ledger_report.all_evidence_ids.iter().cloned());
            ids.extend(collect_batch_evidence_ids(observations));
            if let Some(pctx) = portfolio_ctx {
                ids.push(pctx.portfolio_evidence_id.to_string());
            }
        }
    }
    ids.sort();
    ids.dedup();
    ids
}

fn collect_batch_evidence_ids(observations: &LiveObservationBatch) -> Vec<String> {
    let mut out = Vec::with_capacity(observations.total_envelopes());
    out.extend(observations.quotes.iter().map(|e| e.evidence_id.clone()));
    out.extend(observations.ohlcv.iter().map(|e| e.evidence_id.clone()));
    out.extend(
        observations
            .macro_series
            .iter()
            .map(|e| e.evidence_id.clone()),
    );
    out.extend(
        observations
            .sec_filings
            .iter()
            .map(|e| e.evidence_id.clone()),
    );
    out.extend(
        observations
            .consensus_estimates
            .iter()
            .map(|e| e.evidence_id.clone()),
    );
    out
}

impl fmt::Display for DispatchDraft {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "[{}] {}: {}",
            self.agent.callsign(),
            self.title,
            self.summary
        )
    }
}
