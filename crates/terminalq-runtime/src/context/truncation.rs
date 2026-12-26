//! Deterministic token/byte budgeting, mandatory safety/dissent/conflict
//! preservation, and durable OpenAPI-compatible `ContextTruncationReceipt`s.

use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use terminalq_domain::bot::BotVersion;
use terminalq_domain::ids::Revision;

use crate::context::fence::{
    FenceError, FencedEvidenceBlock, FencedEvidenceInput, UntrustedEvidenceKind,
    fence_untrusted_evidence, truncate_fenced_block_to_byte_limit, validate_fence_ref_id,
    verify_prompt_fencing,
};
use crate::harness::DEFAULT_MAX_PROMPT_BYTES;

/// Minimum preserved body bytes required before partial truncation is preferred
/// over clean whole-item omission.
pub const DEFAULT_MIN_PARTIAL_BODY_BYTES: usize = 32;

/// Separator placed between prompt sections and fenced evidence blocks.
const BLOCK_SEPARATOR: &str = "\n\n";

/// Conservative per-byte weight in quarter-tokens (`1` = 0.25 tokens/byte).
///
/// - ASCII alphanumeric and whitespace (`0.25` tokens/byte) match typical prose.
/// - ASCII punctuation and control characters (`0.75` tokens/byte) conservatively
///   bound minified JSON, XML-escaped HTML, and code syntax without undercount.
/// - Non-ASCII UTF-8 bytes (`0.50` tokens/byte, i.e. `1.0` token per 2-byte char,
///   `1.5` tokens per 3-byte CJK char, `2.0` tokens per 4-byte emoji) prevent
///   multi-byte Unicode undercounting.
#[inline]
pub(crate) const fn byte_quarter_token_weight(byte: u8) -> u64 {
    if byte.is_ascii_alphanumeric()
        || byte == b' '
        || byte == b'\n'
        || byte == b'\r'
        || byte == b'\t'
    {
        1
    } else if !byte.is_ascii() {
        2
    } else {
        3
    }
}

/// Exact additive quarter-token sum across all UTF-8 bytes in `text`.
///
/// Positive per-byte weights guarantee both strict monotonicity with respect to
/// prefix truncation and exact additivity across concatenated slices.
pub(crate) const fn estimate_quarter_tokens(text: &str) -> u64 {
    let bytes = text.as_bytes();
    let mut total = 0u64;
    let mut idx = 0usize;
    while idx < bytes.len() {
        total = total.saturating_add(byte_quarter_token_weight(bytes[idx]));
        idx += 1;
    }
    total
}

/// Deterministic, strictly monotonic, conservative token estimator.
///
/// Weights ASCII prose at `0.25` tokens/byte, non-ASCII UTF-8 bytes at `0.50`
/// tokens/byte, and ASCII punctuation/symbols at `0.75` tokens/byte so minified
/// JSON, XML-escaped HTML, code, and CJK text are budgeted conservatively while
/// truncating bytes can never increase token usage.
pub const fn estimate_tokens(text: &str) -> u64 {
    if text.is_empty() {
        0
    } else {
        estimate_quarter_tokens(text).div_ceil(4)
    }
}

/// Deterministic retention priority tier for an authorized evidence candidate.
///
/// Mandatory tiers (`MandatorySafety`, `MandatoryDissent`, `MandatoryConflict`)
/// are never silently dropped or partially truncated: if they cannot fit inside
/// the remaining turn budget, context assembly fails closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextPriority {
    MandatorySafety,
    MandatoryDissent,
    MandatoryConflict,
    TriggeringInput,
    ToolEvidence,
    RoomMessage,
    RoomArtifact,
    MemoryConfirmed,
    MemoryInferred,
    SupplementalEvidence,
}

impl ContextPriority {
    /// True for mandatory safety, dissent, and conflict markers that may never
    /// be silently dropped or truncated.
    pub const fn is_mandatory(self) -> bool {
        matches!(
            self,
            Self::MandatorySafety | Self::MandatoryDissent | Self::MandatoryConflict
        )
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MandatorySafety => "mandatory_safety",
            Self::MandatoryDissent => "mandatory_dissent",
            Self::MandatoryConflict => "mandatory_conflict",
            Self::TriggeringInput => "triggering_input",
            Self::ToolEvidence => "tool_evidence",
            Self::RoomMessage => "room_message",
            Self::RoomArtifact => "room_artifact",
            Self::MemoryConfirmed => "memory_confirmed",
            Self::MemoryInferred => "memory_inferred",
            Self::SupplementalEvidence => "supplemental_evidence",
        }
    }
}

impl fmt::Display for ContextPriority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Machine-readable reason why an authorized input was omitted or partially truncated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OmissionReason {
    TokenBudgetExceeded,
    ByteBudgetExceeded,
}

impl OmissionReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TokenBudgetExceeded => "token_budget_exceeded",
            Self::ByteBudgetExceeded => "byte_budget_exceeded",
        }
    }
}

impl fmt::Display for OmissionReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Audit record for one authorized evidence input included in the assembled prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IncludedRefRecord {
    pub ref_id: String,
    pub kind: UntrustedEvidenceKind,
    pub priority: ContextPriority,
    pub estimated_tokens: u64,
    pub rendered_bytes: usize,
    pub partially_truncated: bool,
    pub omitted_bytes: usize,
}

/// Audit record for one authorized evidence input omitted due to budget limits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OmittedRefRecord {
    pub ref_id: String,
    pub kind: UntrustedEvidenceKind,
    pub priority: ContextPriority,
    pub reason: OmissionReason,
    pub estimated_tokens: u64,
    pub rendered_bytes: usize,
}

/// Ordered deterministic decision log entry recorded in [`ContextTruncationReceipt`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum TruncationDecision {
    Included {
        ref_id: String,
        kind: UntrustedEvidenceKind,
        priority: ContextPriority,
        estimated_tokens: u64,
        rendered_bytes: usize,
    },
    PartiallyTruncated {
        ref_id: String,
        kind: UntrustedEvidenceKind,
        priority: ContextPriority,
        estimated_tokens: u64,
        rendered_bytes: usize,
        omitted_bytes: usize,
        reason: OmissionReason,
    },
    Omitted {
        ref_id: String,
        kind: UntrustedEvidenceKind,
        priority: ContextPriority,
        original_tokens: u64,
        original_bytes: usize,
        reason: OmissionReason,
    },
}

/// Durable receipt capturing authorized input references, policy/instruction
/// versions, budgets, and deterministic truncation decisions for a bot run (R004).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextTruncationReceipt {
    pub input_cutoff_seq: u64,
    pub policy_revision: u64,
    pub bot_instructions_version: u32,
    pub bot_instructions_digest: String,
    pub revocation_epoch: u64,
    pub token_budget: u64,
    pub tokens_estimated: u64,
    pub byte_budget: usize,
    pub bytes_used: usize,
    pub included_refs: Vec<IncludedRefRecord>,
    pub omitted_refs: Vec<OmittedRefRecord>,
    pub decisions: Vec<TruncationDecision>,
    pub truncated: bool,
    pub untrusted_evidence_fenced: bool,
    pub mandatory_markers_preserved: bool,
}

impl ContextTruncationReceipt {
    /// Projects this receipt to the exact closed `contracts/openapi.yaml`
    /// `ContextTruncationReceipt` JSON object (`additionalProperties: false`).
    pub fn to_openapi_json(&self) -> Value {
        let included_refs: Vec<&str> = self
            .included_refs
            .iter()
            .map(|r| r.ref_id.as_str())
            .collect();
        let omitted_refs: Vec<&str> = self
            .omitted_refs
            .iter()
            .map(|r| r.ref_id.as_str())
            .collect();
        json!({
            "input_cutoff_seq": self.input_cutoff_seq,
            "policy_revision": self.policy_revision,
            "bot_instructions_version": self.bot_instructions_version,
            "included_ref_count": included_refs.len(),
            "omitted_ref_count": omitted_refs.len(),
            "included_refs": included_refs,
            "omitted_refs": omitted_refs,
            "truncated": self.truncated,
            "untrusted_evidence_fenced": self.untrusted_evidence_fenced,
        })
    }

    /// Validates all structural, count, hygiene and budget invariants on this receipt.
    pub fn validate(&self) -> Result<(), TruncationError> {
        if self.bot_instructions_version == 0 {
            return Err(TruncationError::InvalidReceipt {
                reason: "bot_instructions_version must be >= 1".to_owned(),
            });
        }
        if self.bot_instructions_digest.len() != 64
            || !self
                .bot_instructions_digest
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err(TruncationError::InvalidReceipt {
                reason:
                    "bot_instructions_digest must be a 64-character lowercase SHA-256 hex digest"
                        .to_owned(),
            });
        }
        if !self.untrusted_evidence_fenced {
            return Err(TruncationError::InvalidReceipt {
                reason: "untrusted_evidence_fenced must be true".to_owned(),
            });
        }
        if !self.mandatory_markers_preserved {
            return Err(TruncationError::InvalidReceipt {
                reason: "mandatory_markers_preserved must be true".to_owned(),
            });
        }
        if self.tokens_estimated > self.token_budget {
            return Err(TruncationError::InvalidReceipt {
                reason: format!(
                    "tokens_estimated ({}) exceeds token_budget ({})",
                    self.tokens_estimated, self.token_budget
                ),
            });
        }
        if self.bytes_used > self.byte_budget {
            return Err(TruncationError::InvalidReceipt {
                reason: format!(
                    "bytes_used ({}) exceeds byte_budget ({})",
                    self.bytes_used, self.byte_budget
                ),
            });
        }

        let mut seen = BTreeSet::new();
        let mut any_partial = false;
        for rec in &self.included_refs {
            validate_fence_ref_id(&rec.ref_id)?;
            if !seen.insert(rec.ref_id.as_str()) {
                return Err(TruncationError::DuplicateRefId {
                    ref_id: rec.ref_id.clone(),
                });
            }
            if rec.partially_truncated {
                any_partial = true;
            }
        }
        for rec in &self.omitted_refs {
            validate_fence_ref_id(&rec.ref_id)?;
            if !seen.insert(rec.ref_id.as_str()) {
                return Err(TruncationError::DuplicateRefId {
                    ref_id: rec.ref_id.clone(),
                });
            }
        }

        let expected_truncated = !self.omitted_refs.is_empty() || any_partial;
        if self.truncated != expected_truncated {
            return Err(TruncationError::InvalidReceipt {
                reason: format!(
                    "truncated flag ({}) disagrees with omitted/partial state ({expected_truncated})",
                    self.truncated
                ),
            });
        }
        Ok(())
    }
}

/// Configuration controlling deterministic token and byte budgeting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BudgetingConfig {
    pub token_budget: u64,
    pub byte_budget: usize,
    pub allow_partial_truncation: bool,
    pub min_partial_body_bytes: usize,
}

impl BudgetingConfig {
    /// Creates a validated budgeting configuration bounded by the adapter's
    /// maximum prompt size (`DEFAULT_MAX_PROMPT_BYTES`).
    pub fn from_token_budget(token_budget: u64) -> Result<Self, TruncationError> {
        let derived_bytes = usize::try_from(token_budget.saturating_mul(4))
            .unwrap_or(usize::MAX)
            .min(DEFAULT_MAX_PROMPT_BYTES);
        Self::new(token_budget, derived_bytes, true)
    }

    /// Creates a validated budgeting configuration with explicit token and byte caps.
    pub fn new(
        token_budget: u64,
        byte_budget: usize,
        allow_partial_truncation: bool,
    ) -> Result<Self, TruncationError> {
        if token_budget == 0 {
            return Err(TruncationError::InvalidBudget {
                reason: "token_budget must be >= 1".to_owned(),
            });
        }
        if byte_budget == 0 || byte_budget > DEFAULT_MAX_PROMPT_BYTES {
            return Err(TruncationError::InvalidBudget {
                reason: format!("byte_budget must be in 1..={DEFAULT_MAX_PROMPT_BYTES}"),
            });
        }
        Ok(Self {
            token_budget,
            byte_budget,
            allow_partial_truncation,
            min_partial_body_bytes: DEFAULT_MIN_PARTIAL_BODY_BYTES,
        })
    }

    pub fn with_min_partial_body_bytes(mut self, min_bytes: usize) -> Self {
        self.min_partial_body_bytes = min_bytes.max(1);
        self
    }

    /// Upper bound on UTF-8 bytes allowed under both `byte_budget` and
    /// `token_budget` (every byte costs at least 1 quarter-token).
    pub(crate) fn effective_max_bytes(self) -> usize {
        let token_byte_cap =
            usize::try_from(self.token_budget.saturating_mul(4)).unwrap_or(usize::MAX);
        self.byte_budget.min(token_byte_cap)
    }
}

/// Authorized evidence candidate submitted for deterministic fencing and budgeting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BudgetCandidate {
    pub input: FencedEvidenceInput,
    pub priority: ContextPriority,
    /// Higher values are retained before lower values within the same priority tier.
    pub recency_key: u64,
    /// Canonical rendering order `(section_order, chronological_seq, ref_id)`.
    pub display_order: (u8, u64, String),
}

/// Output of [`select_and_budget_evidence`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BudgetedPrompt {
    pub prompt_payload: String,
    pub receipt: ContextTruncationReceipt,
}

/// Metadata required to finalize a [`ContextTruncationReceipt`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceiptMetadata {
    pub input_cutoff_seq: u64,
    pub policy_revision: Revision,
    pub bot_instructions_version: BotVersion,
    pub bot_instructions_digest: String,
    pub revocation_epoch: u64,
}

/// Fail-closed errors returned by deterministic context budgeting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TruncationError {
    InvalidBudget {
        reason: String,
    },
    DuplicateRefId {
        ref_id: String,
    },
    Fence(FenceError),
    InsufficientBudgetForTrustedPolicy {
        required_tokens: u64,
        token_budget: u64,
        required_bytes: usize,
        byte_budget: usize,
    },
    InsufficientBudgetForMandatoryMarker {
        ref_id: String,
        priority: ContextPriority,
        required_tokens: u64,
        token_budget: u64,
        required_bytes: usize,
        byte_budget: usize,
    },
    InvalidReceipt {
        reason: String,
    },
}

impl From<FenceError> for TruncationError {
    fn from(value: FenceError) -> Self {
        Self::Fence(value)
    }
}

impl fmt::Display for TruncationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidBudget { reason } => write!(f, "invalid context budget: {reason}"),
            Self::DuplicateRefId { ref_id } => {
                write!(
                    f,
                    "duplicate evidence ref_id '{ref_id}' in context assembly"
                )
            }
            Self::Fence(err) => err.fmt(f),
            Self::InsufficientBudgetForTrustedPolicy {
                required_tokens,
                token_budget,
                required_bytes,
                byte_budget,
            } => write!(
                f,
                "remaining turn budget ({token_budget} tokens / {byte_budget} bytes) cannot fit mandatory trusted policy ({required_tokens} tokens / {required_bytes} bytes)"
            ),
            Self::InsufficientBudgetForMandatoryMarker {
                ref_id,
                priority,
                required_tokens,
                token_budget,
                required_bytes,
                byte_budget,
            } => write!(
                f,
                "remaining turn budget ({token_budget} tokens / {byte_budget} bytes) cannot fit mandatory {priority} marker '{ref_id}' ({required_tokens} tokens / {required_bytes} bytes)"
            ),
            Self::InvalidReceipt { reason } => {
                write!(f, "invalid context truncation receipt: {reason}")
            }
        }
    }
}

impl std::error::Error for TruncationError {}

struct SelectedBlock {
    display_order: (u8, u64, String),
    block: FencedEvidenceBlock,
}

fn classify_omission_reason(needed_quarter_tokens: u64, config: BudgetingConfig) -> OmissionReason {
    let needed_tokens = needed_quarter_tokens.div_ceil(4);
    if needed_tokens > config.token_budget {
        OmissionReason::TokenBudgetExceeded
    } else {
        OmissionReason::ByteBudgetExceeded
    }
}

/// Truncates `full` so the rendered fenced block fits strictly within BOTH
/// `max_total_bytes` and `max_quarter_tokens` while preserving at least
/// `min_body_bytes` of escaped body inside intact delimiters.
pub(crate) fn truncate_fenced_block_to_budget(
    full: &FencedEvidenceBlock,
    max_total_bytes: usize,
    max_quarter_tokens: u64,
    min_body_bytes: usize,
) -> Option<(FencedEvidenceBlock, usize)> {
    let first = truncate_fenced_block_to_byte_limit(full, max_total_bytes, min_body_bytes)?;
    if estimate_quarter_tokens(&first.0.rendered) <= max_quarter_tokens {
        return Some(first);
    }

    let mut lo = 1usize;
    let mut hi = max_total_bytes.saturating_sub(1);
    let mut best: Option<(FencedEvidenceBlock, usize)> = None;

    while lo <= hi {
        let mid = lo + (hi - lo) / 2;
        match truncate_fenced_block_to_byte_limit(full, mid, min_body_bytes) {
            Some((block, omitted)) => {
                if estimate_quarter_tokens(&block.rendered) <= max_quarter_tokens {
                    best = Some((block, omitted));
                    lo = mid.saturating_add(1);
                } else {
                    if mid == 0 {
                        break;
                    }
                    hi = mid - 1;
                }
            }
            None => {
                lo = mid.saturating_add(1);
            }
        }
    }

    best
}

/// Deterministically fences, prioritizes, budgets, and renders authorized
/// evidence blocks alongside `trusted_policy_section`, failing closed if the
/// trusted policy or any mandatory safety/dissent/conflict marker cannot fit.
pub fn select_and_budget_evidence(
    trusted_policy_section: &str,
    candidates: Vec<BudgetCandidate>,
    config: BudgetingConfig,
    receipt_meta: ReceiptMetadata,
) -> Result<BudgetedPrompt, TruncationError> {
    if config.token_budget == 0
        || config.byte_budget == 0
        || config.byte_budget > DEFAULT_MAX_PROMPT_BYTES
    {
        return Err(TruncationError::InvalidBudget {
            reason: format!(
                "token_budget must be >= 1 and byte_budget in 1..={DEFAULT_MAX_PROMPT_BYTES}"
            ),
        });
    }

    let effective_max_bytes = config.effective_max_bytes();
    let max_quarter_tokens = config.token_budget.saturating_mul(4);
    let policy_bytes = trusted_policy_section.len();
    let policy_quarter_tokens = estimate_quarter_tokens(trusted_policy_section);
    let policy_tokens = policy_quarter_tokens.div_ceil(4);
    if policy_bytes > effective_max_bytes || policy_quarter_tokens > max_quarter_tokens {
        return Err(TruncationError::InsufficientBudgetForTrustedPolicy {
            required_tokens: policy_tokens,
            token_budget: config.token_budget,
            required_bytes: policy_bytes,
            byte_budget: config.byte_budget,
        });
    }

    // Reject duplicate ref_ids up front so receipts are strictly unambiguous.
    let mut seen_refs = BTreeSet::new();
    for candidate in &candidates {
        validate_fence_ref_id(&candidate.input.ref_id)?;
        if !seen_refs.insert(candidate.input.ref_id.as_str()) {
            return Err(TruncationError::DuplicateRefId {
                ref_id: candidate.input.ref_id.clone(),
            });
        }
    }

    let (mut mandatory, mut optional): (Vec<BudgetCandidate>, Vec<BudgetCandidate>) = candidates
        .into_iter()
        .partition(|c| c.priority.is_mandatory());

    // Deterministic ordering for mandatory markers.
    mandatory.sort_by(|a, b| {
        a.priority
            .cmp(&b.priority)
            .then_with(|| a.display_order.cmp(&b.display_order))
            .then_with(|| a.input.ref_id.cmp(&b.input.ref_id))
    });

    // Deterministic priority + recency ordering for optional items.
    optional.sort_by(|a, b| {
        a.priority
            .cmp(&b.priority)
            .then_with(|| Reverse(a.recency_key).cmp(&Reverse(b.recency_key)))
            .then_with(|| a.input.ref_id.cmp(&b.input.ref_id))
    });

    let sep_bytes = BLOCK_SEPARATOR.len();
    let sep_quarter_tokens = estimate_quarter_tokens(BLOCK_SEPARATOR);
    let mut current_bytes = policy_bytes;
    let mut current_quarter_tokens = policy_quarter_tokens;
    let mut selected_blocks: Vec<SelectedBlock> = Vec::new();
    let mut included_refs: Vec<IncludedRefRecord> = Vec::new();
    let mut omitted_refs: Vec<OmittedRefRecord> = Vec::new();
    let mut decisions: Vec<TruncationDecision> = Vec::new();
    let mut any_partial = false;

    // Phase 1: Mandatory safety, dissent, and conflict markers (fail closed if they do not fit).
    for candidate in mandatory {
        let block = fence_untrusted_evidence(&candidate.input)?;
        let block_bytes = block.rendered.len();
        let block_quarter_tokens = estimate_quarter_tokens(&block.rendered);
        let needed_bytes = current_bytes
            .saturating_add(sep_bytes)
            .saturating_add(block_bytes);
        let needed_quarter_tokens = current_quarter_tokens
            .saturating_add(sep_quarter_tokens)
            .saturating_add(block_quarter_tokens);
        if needed_bytes > effective_max_bytes || needed_quarter_tokens > max_quarter_tokens {
            return Err(TruncationError::InsufficientBudgetForMandatoryMarker {
                ref_id: block.ref_id,
                priority: candidate.priority,
                required_tokens: needed_quarter_tokens.div_ceil(4),
                token_budget: config.token_budget,
                required_bytes: needed_bytes,
                byte_budget: config.byte_budget,
            });
        }

        let block_tokens = block_quarter_tokens.div_ceil(4);
        current_bytes = needed_bytes;
        current_quarter_tokens = needed_quarter_tokens;

        included_refs.push(IncludedRefRecord {
            ref_id: block.ref_id.clone(),
            kind: block.kind,
            priority: candidate.priority,
            estimated_tokens: block_tokens,
            rendered_bytes: block_bytes,
            partially_truncated: false,
            omitted_bytes: 0,
        });
        decisions.push(TruncationDecision::Included {
            ref_id: block.ref_id.clone(),
            kind: block.kind,
            priority: candidate.priority,
            estimated_tokens: block_tokens,
            rendered_bytes: block_bytes,
        });
        selected_blocks.push(SelectedBlock {
            display_order: candidate.display_order,
            block,
        });
    }

    // Phase 2: Optional evidence items in strict deterministic priority/recency order.
    for candidate in optional {
        let full_block = fence_untrusted_evidence(&candidate.input)?;
        let full_bytes = full_block.rendered.len();
        let full_quarter_tokens = estimate_quarter_tokens(&full_block.rendered);
        let full_tokens = full_quarter_tokens.div_ceil(4);
        let needed_bytes = current_bytes
            .saturating_add(sep_bytes)
            .saturating_add(full_bytes);
        let needed_quarter_tokens = current_quarter_tokens
            .saturating_add(sep_quarter_tokens)
            .saturating_add(full_quarter_tokens);

        if needed_bytes <= effective_max_bytes && needed_quarter_tokens <= max_quarter_tokens {
            current_bytes = needed_bytes;
            current_quarter_tokens = needed_quarter_tokens;
            included_refs.push(IncludedRefRecord {
                ref_id: full_block.ref_id.clone(),
                kind: full_block.kind,
                priority: candidate.priority,
                estimated_tokens: full_tokens,
                rendered_bytes: full_bytes,
                partially_truncated: false,
                omitted_bytes: 0,
            });
            decisions.push(TruncationDecision::Included {
                ref_id: full_block.ref_id.clone(),
                kind: full_block.kind,
                priority: candidate.priority,
                estimated_tokens: full_tokens,
                rendered_bytes: full_bytes,
            });
            selected_blocks.push(SelectedBlock {
                display_order: candidate.display_order,
                block: full_block,
            });
            continue;
        }

        let reason = classify_omission_reason(needed_quarter_tokens, config);

        if config.allow_partial_truncation {
            let overhead_bytes = current_bytes.saturating_add(sep_bytes);
            let overhead_quarter_tokens = current_quarter_tokens.saturating_add(sep_quarter_tokens);
            if effective_max_bytes > overhead_bytes && max_quarter_tokens > overhead_quarter_tokens
            {
                let avail_bytes = effective_max_bytes - overhead_bytes;
                let avail_quarter_tokens = max_quarter_tokens - overhead_quarter_tokens;
                if let Some((partial_block, omitted_bytes)) = truncate_fenced_block_to_budget(
                    &full_block,
                    avail_bytes,
                    avail_quarter_tokens,
                    config.min_partial_body_bytes,
                ) {
                    let partial_bytes = partial_block.rendered.len();
                    let partial_quarter_tokens = estimate_quarter_tokens(&partial_block.rendered);
                    let partial_tokens = partial_quarter_tokens.div_ceil(4);
                    current_bytes = overhead_bytes.saturating_add(partial_bytes);
                    current_quarter_tokens =
                        overhead_quarter_tokens.saturating_add(partial_quarter_tokens);
                    any_partial = true;

                    included_refs.push(IncludedRefRecord {
                        ref_id: partial_block.ref_id.clone(),
                        kind: partial_block.kind,
                        priority: candidate.priority,
                        estimated_tokens: partial_tokens,
                        rendered_bytes: partial_bytes,
                        partially_truncated: true,
                        omitted_bytes,
                    });
                    decisions.push(TruncationDecision::PartiallyTruncated {
                        ref_id: partial_block.ref_id.clone(),
                        kind: partial_block.kind,
                        priority: candidate.priority,
                        estimated_tokens: partial_tokens,
                        rendered_bytes: partial_bytes,
                        omitted_bytes,
                        reason,
                    });
                    selected_blocks.push(SelectedBlock {
                        display_order: candidate.display_order,
                        block: partial_block,
                    });
                    continue;
                }
            }
        }

        omitted_refs.push(OmittedRefRecord {
            ref_id: full_block.ref_id.clone(),
            kind: full_block.kind,
            priority: candidate.priority,
            reason,
            estimated_tokens: full_tokens,
            rendered_bytes: full_bytes,
        });
        decisions.push(TruncationDecision::Omitted {
            ref_id: full_block.ref_id,
            kind: full_block.kind,
            priority: candidate.priority,
            original_tokens: full_tokens,
            original_bytes: full_bytes,
            reason,
        });
    }

    // Render selected blocks in canonical chronological/section order.
    selected_blocks.sort_by(|a, b| {
        a.display_order
            .cmp(&b.display_order)
            .then_with(|| a.block.ref_id.cmp(&b.block.ref_id))
    });

    let mut prompt_payload = String::with_capacity(current_bytes);
    prompt_payload.push_str(trusted_policy_section);
    for selected in &selected_blocks {
        prompt_payload.push_str(BLOCK_SEPARATOR);
        prompt_payload.push_str(&selected.block.rendered);
    }

    debug_assert_eq!(prompt_payload.len(), current_bytes);
    debug_assert_eq!(
        estimate_quarter_tokens(&prompt_payload),
        current_quarter_tokens
    );
    verify_prompt_fencing(&prompt_payload)?;

    let bytes_used = prompt_payload.len();
    let tokens_estimated = estimate_tokens(&prompt_payload);
    let truncated = !omitted_refs.is_empty() || any_partial;

    let receipt = ContextTruncationReceipt {
        input_cutoff_seq: receipt_meta.input_cutoff_seq,
        policy_revision: receipt_meta.policy_revision.get(),
        bot_instructions_version: receipt_meta.bot_instructions_version.get(),
        bot_instructions_digest: receipt_meta.bot_instructions_digest,
        revocation_epoch: receipt_meta.revocation_epoch,
        token_budget: config.token_budget,
        tokens_estimated,
        byte_budget: config.byte_budget,
        bytes_used,
        included_refs,
        omitted_refs,
        decisions,
        truncated,
        untrusted_evidence_fenced: true,
        mandatory_markers_preserved: true,
    };
    receipt.validate()?;

    Ok(BudgetedPrompt {
        prompt_payload,
        receipt,
    })
}
