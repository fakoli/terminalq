//! Strict pure-Rust RFC 4180 CSV and JSON ingestion for local portfolios and
//! target-mix allocations, feeding validated books directly into
//! `terminalq-finance`.

use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use terminalq_finance::{
    AssetClass, CapEvaluation, FinanceError, HoldingInput, PortfolioDrift, RiskBand, TargetMix,
    ValuedPortfolio, apply_cap_policy, compute_portfolio_drift, value_portfolio,
};
use thiserror::Error;

use crate::DEFAULT_MAX_PAYLOAD_BYTES;
use crate::watchlist_ingest::ValidatedWatchlist;

/// Supported ISO 4217 3-letter uppercase currency codes.
const VALID_ISO_CURRENCIES: &[&str] = &[
    "AED", "AUD", "BRL", "CAD", "CHF", "CNY", "CZK", "DKK", "EUR", "GBP", "HKD", "HUF", "ILS",
    "INR", "JPY", "KRW", "MXN", "NOK", "NZD", "PLN", "SAR", "SEK", "SGD", "TRY", "TWD", "USD",
    "ZAR",
];

/// Tolerance for target-mix percentage sums (`100.0 ± 0.1`, PRD R003).
pub const TARGET_MIX_SUM_TOLERANCE_PCT: f64 = 0.1;

/// Input file format for portfolio, target-mix, or watchlist ingestion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PortfolioIngestFormat {
    Csv,
    Json,
}

impl PortfolioIngestFormat {
    /// Infers format strictly from a file extension (`csv` or `json`).
    pub fn from_path(path: &Path) -> Result<Self, IngestError> {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase);
        match ext.as_deref() {
            Some("csv") => Ok(Self::Csv),
            Some("json") => Ok(Self::Json),
            _ => Err(IngestError::ValidationFailed {
                issues: vec![ValidationIssue {
                    field: "path".to_string(),
                    row: None,
                    code: "unsupported_format".to_string(),
                    message: "file extension must be .csv or .json".to_string(),
                }],
            }),
        }
    }
}

/// Structured field-level validation error reported on fail-closed ingestion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationIssue {
    pub field: String,
    pub row: Option<usize>,
    pub code: String,
    pub message: String,
}

/// Fail-closed ingestion errors.
#[derive(Debug, Error)]
pub enum IngestError {
    #[error("payload exceeds maximum allowed size of {max_bytes} bytes (got {actual_bytes} bytes)")]
    PayloadTooLarge {
        max_bytes: usize,
        actual_bytes: usize,
    },

    #[error("payload is not valid UTF-8: {message}")]
    InvalidUtf8 { message: String },

    #[error("path rejected due to symlink escape or unsafe filesystem target ({path}): {reason}")]
    SymlinkEscape { path: PathBuf, reason: String },

    #[error("failed to read input file ({path}): {reason}")]
    Io { path: PathBuf, reason: String },

    #[error("malformed CSV at row {row}: {message}")]
    MalformedCsv {
        row: usize,
        column: Option<usize>,
        message: String,
    },

    #[error("malformed JSON payload: {message}")]
    MalformedJson { message: String },

    #[error("portfolio validation failed with {} issue(s)", issues.len())]
    ValidationFailed { issues: Vec<ValidationIssue> },

    #[error("financial calculation failed: {0}")]
    Finance(#[from] FinanceError),
}

impl IngestError {
    /// Returns structured field-level validation issues when available.
    pub fn issues(&self) -> &[ValidationIssue] {
        match self {
            Self::ValidationFailed { issues } => issues,
            _ => &[],
        }
    }
}

/// Options governing bounded file reads, date validation, and finance evaluation.
#[derive(Debug, Clone)]
pub struct PortfolioIngestOptions {
    /// Reference UTC timestamp used to reject future `as_of` dates.
    pub reference_now: DateTime<Utc>,
    /// Maximum UTF-8 byte count permitted per file.
    pub max_bytes: usize,
    /// Optional root directory; if set, files must reside inside this directory
    /// without traversing any symlink or escaping via `..`.
    pub allowed_root: Option<PathBuf>,
    /// Risk band applied when evaluating single-name concentration caps.
    pub risk_band: RiskBand,
}

impl Default for PortfolioIngestOptions {
    fn default() -> Self {
        Self {
            reference_now: DateTime::<Utc>::from(std::time::SystemTime::now()),
            max_bytes: DEFAULT_MAX_PAYLOAD_BYTES,
            allowed_root: None,
            risk_band: RiskBand::Balanced,
        }
    }
}

/// Validated target asset-class allocation summing to `100.0 ± 0.1`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ValidatedTargetMix {
    pub equity_pct: f64,
    pub fixed_income_pct: f64,
    pub cash_pct: f64,
    pub sum_pct: f64,
}

impl ValidatedTargetMix {
    /// Validates finite non-negative percentages summing to `100.0 ± 0.1`.
    pub fn new(equity_pct: f64, fixed_income_pct: f64, cash_pct: f64) -> Result<Self, IngestError> {
        let mut issues = Vec::new();
        for (field, value) in [
            ("equity_pct", equity_pct),
            ("fixed_income_pct", fixed_income_pct),
            ("cash_pct", cash_pct),
        ] {
            if !value.is_finite() {
                issues.push(ValidationIssue {
                    field: field.to_string(),
                    row: None,
                    code: "non_finite_number".to_string(),
                    message: format!("{field} must be a finite number"),
                });
            } else if !(0.0..=100.0).contains(&value) {
                issues.push(ValidationIssue {
                    field: field.to_string(),
                    row: None,
                    code: "out_of_range".to_string(),
                    message: format!("{field} must be between 0.0 and 100.0, got {value}"),
                });
            }
        }
        if !issues.is_empty() {
            return Err(IngestError::ValidationFailed { issues });
        }

        let sum_pct = equity_pct + fixed_income_pct + cash_pct;
        if (sum_pct - 100.0).abs() > TARGET_MIX_SUM_TOLERANCE_PCT + 1e-9 {
            return Err(IngestError::ValidationFailed {
                issues: vec![ValidationIssue {
                    field: "target_mix".to_string(),
                    row: None,
                    code: "target_mix_sum_out_of_tolerance".to_string(),
                    message: format!(
                        "target mix must sum to 100.0 ± 0.1, got {sum_pct:.4} (equity={equity_pct}, fixed_income={fixed_income_pct}, cash={cash_pct})"
                    ),
                }],
            });
        }

        Ok(Self {
            equity_pct,
            fixed_income_pct,
            cash_pct,
            sum_pct,
        })
    }

    /// Converts to `terminalq-finance`'s integer `TargetMix` summing to exact `100%`
    /// using deterministic largest-remainder rounding.
    pub fn to_finance_target_mix(self) -> TargetMix {
        let scale = if self.sum_pct > 0.0 {
            100.0 / self.sum_pct
        } else {
            1.0
        };
        let raw = [
            self.equity_pct * scale,
            self.fixed_income_pct * scale,
            self.cash_pct * scale,
        ];
        let mut floors = [0u8; 3];
        let mut remainders = [(0usize, 0.0f64); 3];
        let mut sum: u16 = 0;
        for idx in 0..3 {
            let f = raw[idx].floor().clamp(0.0, 100.0) as u8;
            floors[idx] = f;
            sum += u16::from(f);
            remainders[idx] = (idx, raw[idx] - f64::from(f));
        }
        remainders.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let mut remaining = 100u16.saturating_sub(sum);
        for (idx, _) in remainders {
            if remaining == 0 {
                break;
            }
            floors[idx] = floors[idx].saturating_add(1);
            remaining -= 1;
        }
        TargetMix::new(floors[0], floors[1], floors[2])
            .expect("largest-remainder target mix always sums to 100")
    }
}

/// Fully validated local portfolio book paired with exact `terminalq-finance` outputs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ValidatedPortfolioBook {
    pub as_of: String,
    pub currency: String,
    pub valued_portfolio: ValuedPortfolio,
    pub cap_evaluation: CapEvaluation,
    pub target_mix: Option<ValidatedTargetMix>,
    pub drift: Option<PortfolioDrift>,
    pub watchlist: Option<ValidatedWatchlist>,
    pub content_sha256: String,
}

impl ValidatedPortfolioBook {
    /// Attaches a validated target mix, computes exact drift via `terminalq-finance`,
    /// and updates the canonical content digest.
    pub fn with_target_mix(mut self, target_mix: ValidatedTargetMix) -> Result<Self, IngestError> {
        let finance_target = target_mix.to_finance_target_mix();
        let drift = compute_portfolio_drift(&self.valued_portfolio, finance_target)?;
        self.target_mix = Some(target_mix);
        self.drift = Some(drift);
        self.content_sha256 = compute_book_digest(
            &self.as_of,
            &self.currency,
            &self.valued_portfolio,
            self.target_mix.as_ref(),
            self.watchlist.as_ref(),
        );
        Ok(self)
    }

    /// Attaches a validated watchlist and updates the canonical content digest.
    pub fn with_watchlist(mut self, watchlist: ValidatedWatchlist) -> Self {
        self.watchlist = Some(watchlist);
        self.content_sha256 = compute_book_digest(
            &self.as_of,
            &self.currency,
            &self.valued_portfolio,
            self.target_mix.as_ref(),
            self.watchlist.as_ref(),
        );
        self
    }
}

/// Reads a UTF-8 file with strict size limits and symlink-escape protection.
pub fn read_bounded_utf8_file(
    path: &Path,
    allowed_root: Option<&Path>,
    max_bytes: usize,
) -> Result<String, IngestError> {
    validate_path_no_symlink_escape(path, allowed_root)?;

    let mut file = File::open(path).map_err(|error| IngestError::Io {
        path: path.to_path_buf(),
        reason: error.to_string(),
    })?;

    let metadata = file.metadata().map_err(|error| IngestError::Io {
        path: path.to_path_buf(),
        reason: error.to_string(),
    })?;
    if !metadata.is_file() {
        return Err(IngestError::SymlinkEscape {
            path: path.to_path_buf(),
            reason: "target must be a regular file".to_string(),
        });
    }
    if metadata.len() > max_bytes as u64 {
        let actual_bytes = usize::try_from(metadata.len()).unwrap_or(usize::MAX);
        return Err(IngestError::PayloadTooLarge {
            max_bytes,
            actual_bytes,
        });
    }

    let cap = (max_bytes as u64).saturating_add(1);
    let mut bytes = Vec::with_capacity(usize::try_from(metadata.len()).unwrap_or(0).min(max_bytes));
    file.by_ref()
        .take(cap)
        .read_to_end(&mut bytes)
        .map_err(|error| IngestError::Io {
            path: path.to_path_buf(),
            reason: error.to_string(),
        })?;

    if bytes.len() > max_bytes {
        return Err(IngestError::PayloadTooLarge {
            max_bytes,
            actual_bytes: bytes.len(),
        });
    }

    // Re-check symlink safety after reading to narrow TOCTOU windows.
    validate_path_no_symlink_escape(path, allowed_root)?;

    String::from_utf8(bytes).map_err(|error| IngestError::InvalidUtf8 {
        message: error.utf8_error().to_string(),
    })
}

fn validate_path_no_symlink_escape(
    path: &Path,
    allowed_root: Option<&Path>,
) -> Result<(), IngestError> {
    let meta = std::fs::symlink_metadata(path).map_err(|error| IngestError::Io {
        path: path.to_path_buf(),
        reason: error.to_string(),
    })?;
    if meta.file_type().is_symlink() {
        return Err(IngestError::SymlinkEscape {
            path: path.to_path_buf(),
            reason: "symlinks are forbidden for local portfolio ingestion".to_string(),
        });
    }
    if !meta.file_type().is_file() {
        return Err(IngestError::SymlinkEscape {
            path: path.to_path_buf(),
            reason: "target must be a regular file".to_string(),
        });
    }

    // Walk every ancestor component of the provided path to catch symlinked parent directories.
    if let Some(root) = allowed_root {
        let root_meta = std::fs::symlink_metadata(root).map_err(|error| IngestError::Io {
            path: root.to_path_buf(),
            reason: error.to_string(),
        })?;
        if root_meta.file_type().is_symlink() || !root_meta.file_type().is_dir() {
            return Err(IngestError::SymlinkEscape {
                path: root.to_path_buf(),
                reason: "allowed_root must be a non-symlink directory".to_string(),
            });
        }
        let canonical_root = std::fs::canonicalize(root).map_err(|error| IngestError::Io {
            path: root.to_path_buf(),
            reason: error.to_string(),
        })?;

        // Check if path contains parent-dir traversal or intermediate symlinks.
        let mut cursor = PathBuf::new();
        for component in path.components() {
            match component {
                Component::ParentDir => {
                    return Err(IngestError::SymlinkEscape {
                        path: path.to_path_buf(),
                        reason: "parent directory traversal ('..') is forbidden".to_string(),
                    });
                }
                other => {
                    cursor.push(other.as_os_str());
                    if cursor.starts_with(root) && cursor != root {
                        let step_meta = std::fs::symlink_metadata(&cursor).map_err(|error| {
                            IngestError::Io {
                                path: cursor.clone(),
                                reason: error.to_string(),
                            }
                        })?;
                        if step_meta.file_type().is_symlink() {
                            return Err(IngestError::SymlinkEscape {
                                path: cursor,
                                reason: "intermediate path component is a symlink".to_string(),
                            });
                        }
                    }
                }
            }
        }

        let canonical_file = std::fs::canonicalize(path).map_err(|error| IngestError::Io {
            path: path.to_path_buf(),
            reason: error.to_string(),
        })?;
        if !canonical_file.starts_with(&canonical_root) {
            return Err(IngestError::SymlinkEscape {
                path: path.to_path_buf(),
                reason: format!(
                    "resolved path escapes allowed root {}",
                    canonical_root.display()
                ),
            });
        }
    }

    Ok(())
}

/// Pure-Rust RFC 4180 CSV parser returning `(headers, rows)`.
///
/// Rejects unclosed quotes, unexpected quotes in unquoted fields, trailing
/// characters after closing quotes, duplicate headers, and ragged rows.
pub fn parse_rfc4180_csv(input: &str) -> Result<(Vec<String>, Vec<Vec<String>>), IngestError> {
    let content = input.strip_prefix('\u{FEFF}').unwrap_or(input);
    if content.trim().is_empty() {
        return Err(IngestError::MalformedCsv {
            row: 1,
            column: Some(1),
            message: "CSV input is empty".to_string(),
        });
    }

    let mut records: Vec<(usize, Vec<String>)> = Vec::new();
    let mut current_row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut just_closed_quote = false;
    let mut field_started = false;
    let mut row_num: usize = 1;
    let mut chars = content.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    in_quotes = false;
                    just_closed_quote = true;
                }
            } else {
                field.push(ch);
            }
        } else if just_closed_quote {
            match ch {
                ',' => {
                    current_row.push(std::mem::take(&mut field));
                    just_closed_quote = false;
                    field_started = false;
                }
                '\n' => {
                    current_row.push(std::mem::take(&mut field));
                    records.push((row_num, std::mem::take(&mut current_row)));
                    just_closed_quote = false;
                    field_started = false;
                    row_num += 1;
                }
                '\r' => {
                    if chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                    current_row.push(std::mem::take(&mut field));
                    records.push((row_num, std::mem::take(&mut current_row)));
                    just_closed_quote = false;
                    field_started = false;
                    row_num += 1;
                }
                other => {
                    return Err(IngestError::MalformedCsv {
                        row: row_num,
                        column: Some(current_row.len() + 1),
                        message: format!(
                            "unexpected character {other:?} after closing quote in CSV field"
                        ),
                    });
                }
            }
        } else {
            match ch {
                '"' => {
                    if field_started {
                        return Err(IngestError::MalformedCsv {
                            row: row_num,
                            column: Some(current_row.len() + 1),
                            message: "unexpected quote inside unquoted CSV field".to_string(),
                        });
                    }
                    in_quotes = true;
                    field_started = true;
                }
                ',' => {
                    current_row.push(std::mem::take(&mut field));
                    field_started = false;
                }
                '\n' => {
                    current_row.push(std::mem::take(&mut field));
                    records.push((row_num, std::mem::take(&mut current_row)));
                    field_started = false;
                    row_num += 1;
                }
                '\r' => {
                    if chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                    current_row.push(std::mem::take(&mut field));
                    records.push((row_num, std::mem::take(&mut current_row)));
                    field_started = false;
                    row_num += 1;
                }
                other => {
                    field.push(other);
                    field_started = true;
                }
            }
        }
    }

    if in_quotes {
        return Err(IngestError::MalformedCsv {
            row: row_num,
            column: Some(current_row.len() + 1),
            message: "unclosed quoted field at end of CSV".to_string(),
        });
    }

    if field_started || !current_row.is_empty() || just_closed_quote {
        current_row.push(field);
        records.push((row_num, current_row));
    }

    // Drop completely empty trailing lines only if a single empty field appeared at EOF.
    let mut iter = records.into_iter();
    let (_, raw_headers) = iter.next().ok_or(IngestError::MalformedCsv {
        row: 1,
        column: Some(1),
        message: "CSV header row is missing".to_string(),
    })?;

    let mut headers = Vec::with_capacity(raw_headers.len());
    let mut seen_headers = HashSet::with_capacity(raw_headers.len());
    for (idx, h) in raw_headers.into_iter().enumerate() {
        let normalized = h.trim().to_ascii_lowercase();
        if normalized.is_empty() {
            return Err(IngestError::MalformedCsv {
                row: 1,
                column: Some(idx + 1),
                message: "CSV header name must not be empty".to_string(),
            });
        }
        if !seen_headers.insert(normalized.clone()) {
            return Err(IngestError::MalformedCsv {
                row: 1,
                column: Some(idx + 1),
                message: format!("duplicate CSV header column: {normalized}"),
            });
        }
        headers.push(normalized);
    }

    let expected_cols = headers.len();
    let mut rows = Vec::new();
    for (line_num, row) in iter {
        if row.len() != expected_cols {
            return Err(IngestError::MalformedCsv {
                row: line_num,
                column: Some(row.len()),
                message: format!(
                    "expected {expected_cols} columns matching header, found {}",
                    row.len()
                ),
            });
        }
        rows.push(row);
    }

    Ok((headers, rows))
}

/// Validates and normalizes a security symbol (`^[A-Z][A-Z0-9.-]{0,11}$`).
pub(crate) fn validate_symbol(
    raw: &str,
    row: Option<usize>,
    field: &str,
) -> Result<String, ValidationIssue> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ValidationIssue {
            field: field.to_string(),
            row,
            code: "missing_symbol".to_string(),
            message: "symbol must not be empty".to_string(),
        });
    }
    let normalized = trimmed.to_ascii_uppercase();
    if normalized.len() > 12 {
        return Err(ValidationIssue {
            field: field.to_string(),
            row,
            code: "invalid_symbol".to_string(),
            message: format!("symbol {normalized:?} exceeds maximum length of 12 characters"),
        });
    }
    let mut chars = normalized.chars();
    let first_ok = chars.next().is_some_and(|c| c.is_ascii_uppercase());
    let rest_ok =
        chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '.' || c == '-');
    if !first_ok || !rest_ok {
        return Err(ValidationIssue {
            field: field.to_string(),
            row,
            code: "invalid_symbol".to_string(),
            message: format!("symbol {normalized:?} must match ^[A-Z][A-Z0-9.-]{{0,11}}$"),
        });
    }
    Ok(normalized)
}

fn parse_asset_class(
    raw: &str,
    row: Option<usize>,
    field: &str,
) -> Result<AssetClass, ValidationIssue> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "single_name_equity" | "singlenameequity" => Ok(AssetClass::SingleNameEquity),
        "broad_market_etf" | "broadmarketetf" => Ok(AssetClass::BroadMarketEtf),
        "fixed_income_etf" | "fixedincomeetf" => Ok(AssetClass::FixedIncomeEtf),
        "cash" => Ok(AssetClass::Cash),
        other => Err(ValidationIssue {
            field: field.to_string(),
            row,
            code: "invalid_asset_class".to_string(),
            message: format!(
                "unknown asset_class {other:?}; expected one of single_name_equity, broad_market_etf, fixed_income_etf, cash"
            ),
        }),
    }
}

fn validate_currency(
    raw: &str,
    row: Option<usize>,
    field: &str,
) -> Result<String, ValidationIssue> {
    let trimmed = raw.trim();
    if trimmed.len() != 3 || !trimmed.chars().all(|c| c.is_ascii_alphabetic()) {
        return Err(ValidationIssue {
            field: field.to_string(),
            row,
            code: "invalid_currency".to_string(),
            message: format!("currency {trimmed:?} must be a valid 3-letter ISO 4217 code"),
        });
    }
    let upper = trimmed.to_ascii_uppercase();
    if !VALID_ISO_CURRENCIES.contains(&upper.as_str()) {
        return Err(ValidationIssue {
            field: field.to_string(),
            row,
            code: "invalid_currency".to_string(),
            message: format!("unknown ISO 4217 currency code {upper:?}"),
        });
    }
    Ok(upper)
}

fn validate_as_of(
    raw: &str,
    reference_now: DateTime<Utc>,
    row: Option<usize>,
    field: &str,
) -> Result<String, ValidationIssue> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ValidationIssue {
            field: field.to_string(),
            row,
            code: "invalid_as_of".to_string(),
            message: "as_of date must not be empty".to_string(),
        });
    }

    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        let utc = dt.with_timezone(&Utc);
        if utc > reference_now {
            return Err(ValidationIssue {
                field: field.to_string(),
                row,
                code: "future_as_of".to_string(),
                message: format!(
                    "as_of timestamp {trimmed:?} is in the future relative to {}",
                    reference_now.to_rfc3339()
                ),
            });
        }
        return Ok(utc.format("%Y-%m-%dT%H:%M:%SZ").to_string());
    }

    if let Ok(date) = NaiveDate::parse_from_str(trimmed, "%Y-%m-%d") {
        if date > reference_now.date_naive() {
            return Err(ValidationIssue {
                field: field.to_string(),
                row,
                code: "future_as_of".to_string(),
                message: format!(
                    "as_of date {trimmed:?} is in the future relative to {}",
                    reference_now.date_naive()
                ),
            });
        }
        return Ok(date.format("%Y-%m-%d").to_string());
    }

    Err(ValidationIssue {
        field: field.to_string(),
        row,
        code: "invalid_as_of".to_string(),
        message: format!(
            "as_of {trimmed:?} must be a valid ISO-8601 date (YYYY-MM-DD) or RFC 3339 timestamp"
        ),
    })
}

fn parse_non_negative_f64_str(
    raw: &str,
    row: Option<usize>,
    field: &str,
) -> Result<f64, ValidationIssue> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ValidationIssue {
            field: field.to_string(),
            row,
            code: "missing_number".to_string(),
            message: format!("{field} must not be empty"),
        });
    }
    let value: f64 = trimmed.parse().map_err(|_| ValidationIssue {
        field: field.to_string(),
        row,
        code: "invalid_number".to_string(),
        message: format!("{field} value {trimmed:?} is not a valid number"),
    })?;
    validate_non_negative_f64(value, row, field)
}

fn validate_non_negative_f64(
    value: f64,
    row: Option<usize>,
    field: &str,
) -> Result<f64, ValidationIssue> {
    if !value.is_finite() {
        return Err(ValidationIssue {
            field: field.to_string(),
            row,
            code: "non_finite_number".to_string(),
            message: format!("{field} must be a finite number"),
        });
    }
    if value < 0.0 {
        return Err(ValidationIssue {
            field: field.to_string(),
            row,
            code: "negative_number".to_string(),
            message: format!("{field} must be non-negative, got {value}"),
        });
    }
    Ok(value)
}

fn dollars_to_cents(value: f64, row: Option<usize>, field: &str) -> Result<i64, ValidationIssue> {
    let value = validate_non_negative_f64(value, row, field)?;
    let scaled = (value * 100.0).round();
    if !scaled.is_finite() || scaled < 0.0 || scaled > (i64::MAX as f64) {
        return Err(ValidationIssue {
            field: field.to_string(),
            row,
            code: "numeric_overflow".to_string(),
            message: format!("{field} value {value} overflows integer cents"),
        });
    }
    Ok(scaled as i64)
}

fn parse_optional_change_bps_str(
    raw: Option<&str>,
    row: Option<usize>,
    field: &str,
) -> Result<Option<i64>, ValidationIssue> {
    let Some(text) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let parsed: i64 = text.parse().map_err(|_| ValidationIssue {
        field: field.to_string(),
        row,
        code: "invalid_number".to_string(),
        message: format!("{field} value {text:?} must be an integer basis-point count"),
    })?;
    Ok(Some(parsed))
}

fn parse_optional_u64_shares_f64(
    value: f64,
    row: Option<usize>,
    field: &str,
) -> Result<Option<u64>, ValidationIssue> {
    let value = validate_non_negative_f64(value, row, field)?;
    if (value - value.trunc()).abs() <= 1e-9 && value <= (u64::MAX as f64) {
        Ok(Some(value.trunc() as u64))
    } else {
        Ok(None)
    }
}

struct NormalizedHoldingRow {
    symbol: String,
    name: String,
    asset_class: AssetClass,
    shares: Option<f64>,
    market_value: Option<f64>,
    last_price: Option<f64>,
    change_bps: Option<i64>,
    currency: String,
    as_of: String,
    row_index: usize,
}

fn finalize_portfolio_book(
    rows: Vec<NormalizedHoldingRow>,
    options: &PortfolioIngestOptions,
) -> Result<ValidatedPortfolioBook, IngestError> {
    if rows.is_empty() {
        return Err(IngestError::ValidationFailed {
            issues: vec![ValidationIssue {
                field: "holdings".to_string(),
                row: None,
                code: "empty_holdings".to_string(),
                message: "portfolio must contain at least one holding".to_string(),
            }],
        });
    }

    let mut issues = Vec::new();
    let mut seen_symbols: HashSet<String> = HashSet::with_capacity(rows.len());
    let mut book_currency: Option<String> = None;
    let mut book_as_of: Option<String> = None;
    let mut inputs: Vec<HoldingInput> = Vec::with_capacity(rows.len());

    for row in rows {
        let r = Some(row.row_index);

        let symbol = match validate_symbol(&row.symbol, r, "symbol") {
            Ok(sym) => sym,
            Err(issue) => {
                issues.push(issue);
                continue;
            }
        };

        if !seen_symbols.insert(symbol.clone()) {
            issues.push(ValidationIssue {
                field: "symbol".to_string(),
                row: r,
                code: "duplicate_symbol".to_string(),
                message: format!("duplicate holding symbol: {symbol}"),
            });
            continue;
        }

        match validate_currency(&row.currency, r, "currency") {
            Ok(curr) => {
                if let Some(ref existing) = book_currency {
                    if existing != &curr {
                        issues.push(ValidationIssue {
                            field: "currency".to_string(),
                            row: r,
                            code: "mixed_currency".to_string(),
                            message: format!(
                                "mixed currencies in portfolio: expected {existing}, found {curr}"
                            ),
                        });
                    }
                } else {
                    book_currency = Some(curr);
                }
            }
            Err(issue) => issues.push(issue),
        }

        match validate_as_of(&row.as_of, options.reference_now, r, "as_of") {
            Ok(normalized_as_of) => {
                if let Some(ref existing) = book_as_of {
                    if existing != &normalized_as_of {
                        issues.push(ValidationIssue {
                            field: "as_of".to_string(),
                            row: r,
                            code: "mixed_as_of".to_string(),
                            message: format!(
                                "inconsistent as_of across holdings: expected {existing}, found {normalized_as_of}"
                            ),
                        });
                    }
                } else {
                    book_as_of = Some(normalized_as_of);
                }
            }
            Err(issue) => issues.push(issue),
        }

        let validated_shares = match row.shares {
            Some(s) => match validate_non_negative_f64(s, r, "quantity") {
                Ok(v) => Some(v),
                Err(issue) => {
                    issues.push(issue);
                    None
                }
            },
            None => None,
        };

        let validated_price_cents = match row.last_price {
            Some(p) => match dollars_to_cents(p, r, "last_price") {
                Ok(c) => Some(c),
                Err(issue) => {
                    issues.push(issue);
                    None
                }
            },
            None => None,
        };

        let market_value_cents = match row.market_value {
            Some(mv) => match dollars_to_cents(mv, r, "market_value") {
                Ok(c) => Some(c),
                Err(issue) => {
                    issues.push(issue);
                    None
                }
            },
            None => match (validated_shares, row.last_price) {
                (Some(qty), Some(price)) if price.is_finite() && price >= 0.0 => {
                    let computed = qty * price;
                    match dollars_to_cents(computed, r, "market_value") {
                        Ok(c) => Some(c),
                        Err(issue) => {
                            issues.push(issue);
                            None
                        }
                    }
                }
                _ => {
                    issues.push(ValidationIssue {
                        field: "market_value".to_string(),
                        row: r,
                        code: "missing_valuation".to_string(),
                        message: format!(
                            "holding {symbol} must provide market_value or both quantity and last_price (live mode never fabricates missing prices)"
                        ),
                    });
                    None
                }
            },
        };

        let shares_u64 = match validated_shares {
            Some(s) => parse_optional_u64_shares_f64(s, r, "quantity").unwrap_or(None),
            None => None,
        };

        let display_name = if row.name.trim().is_empty() {
            symbol.clone()
        } else {
            row.name.trim().to_string()
        };

        if let Some(mv_cents) = market_value_cents {
            inputs.push(HoldingInput {
                symbol,
                name: display_name,
                asset_class: row.asset_class,
                shares: shares_u64,
                market_value_cents: mv_cents,
                last_price_cents: validated_price_cents,
                change_bps: row.change_bps,
            });
        }
    }

    if !issues.is_empty() {
        return Err(IngestError::ValidationFailed { issues });
    }

    let as_of = book_as_of.ok_or_else(|| IngestError::ValidationFailed {
        issues: vec![ValidationIssue {
            field: "as_of".to_string(),
            row: None,
            code: "missing_as_of".to_string(),
            message: "portfolio is missing a valid as_of date".to_string(),
        }],
    })?;
    let currency = book_currency.ok_or_else(|| IngestError::ValidationFailed {
        issues: vec![ValidationIssue {
            field: "currency".to_string(),
            row: None,
            code: "missing_currency".to_string(),
            message: "portfolio is missing a valid ISO 4217 currency".to_string(),
        }],
    })?;

    let mut valued_portfolio = value_portfolio(&as_of, &currency, &inputs)?;
    let cap_evaluation = apply_cap_policy(&mut valued_portfolio, options.risk_band)?;
    let content_sha256 = compute_book_digest(&as_of, &currency, &valued_portfolio, None, None);

    Ok(ValidatedPortfolioBook {
        as_of,
        currency,
        valued_portfolio,
        cap_evaluation,
        target_mix: None,
        drift: None,
        watchlist: None,
        content_sha256,
    })
}

/// Parses and validates a local portfolio CSV payload (pure-Rust RFC 4180).
///
/// Required columns: `symbol`, `asset_class`, `currency`, `as_of`, plus either
/// `market_value` or (`quantity`/`shares` and `last_price`).
/// Optional columns: `name`, `quantity`/`shares`, `last_price`, `change_bps`.
pub fn parse_portfolio_csv(
    csv_text: &str,
    options: &PortfolioIngestOptions,
) -> Result<ValidatedPortfolioBook, IngestError> {
    if csv_text.len() > options.max_bytes {
        return Err(IngestError::PayloadTooLarge {
            max_bytes: options.max_bytes,
            actual_bytes: csv_text.len(),
        });
    }

    let (headers, rows) = parse_rfc4180_csv(csv_text)?;
    let col_map: BTreeMap<&str, usize> = headers
        .iter()
        .enumerate()
        .map(|(idx, name)| (name.as_str(), idx))
        .collect();

    const ALLOWED_HEADERS: &[&str] = &[
        "symbol",
        "name",
        "asset_class",
        "quantity",
        "shares",
        "market_value",
        "last_price",
        "change_bps",
        "currency",
        "as_of",
    ];
    let mut header_issues = Vec::new();
    for header in &headers {
        if !ALLOWED_HEADERS.contains(&header.as_str()) {
            header_issues.push(ValidationIssue {
                field: header.clone(),
                row: Some(1),
                code: "unknown_column".to_string(),
                message: format!("unknown CSV column {header:?}"),
            });
        }
    }
    for required in ["symbol", "asset_class", "currency", "as_of"] {
        if !col_map.contains_key(required) {
            header_issues.push(ValidationIssue {
                field: required.to_string(),
                row: Some(1),
                code: "missing_column".to_string(),
                message: format!("required CSV column {required:?} is missing"),
            });
        }
    }
    if col_map.contains_key("quantity") && col_map.contains_key("shares") {
        header_issues.push(ValidationIssue {
            field: "quantity".to_string(),
            row: Some(1),
            code: "ambiguous_column".to_string(),
            message: "CSV must not declare both 'quantity' and 'shares' columns".to_string(),
        });
    }
    if !header_issues.is_empty() {
        return Err(IngestError::ValidationFailed {
            issues: header_issues,
        });
    }

    let get = |row: &[String], name: &str| -> Option<String> {
        col_map.get(name).map(|&idx| row[idx].clone())
    };

    let mut parse_issues = Vec::new();
    let mut normalized_rows = Vec::with_capacity(rows.len());

    for (idx, row) in rows.iter().enumerate() {
        let row_num = idx + 2; // 1-based line number including header
        let symbol = get(row, "symbol").unwrap_or_default();
        let name = get(row, "name").unwrap_or_default();
        let currency = get(row, "currency").unwrap_or_default();
        let as_of = get(row, "as_of").unwrap_or_default();

        let asset_class = match parse_asset_class(
            get(row, "asset_class").as_deref().unwrap_or(""),
            Some(row_num),
            "asset_class",
        ) {
            Ok(ac) => ac,
            Err(issue) => {
                parse_issues.push(issue);
                continue;
            }
        };

        let qty_raw = get(row, "quantity").or_else(|| get(row, "shares"));
        let shares = match qty_raw.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw) => match parse_non_negative_f64_str(raw, Some(row_num), "quantity") {
                Ok(v) => Some(v),
                Err(issue) => {
                    parse_issues.push(issue);
                    None
                }
            },
            None => None,
        };

        let market_value = match get(row, "market_value")
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => match parse_non_negative_f64_str(raw, Some(row_num), "market_value") {
                Ok(v) => Some(v),
                Err(issue) => {
                    parse_issues.push(issue);
                    None
                }
            },
            None => None,
        };

        let last_price = match get(row, "last_price")
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => match parse_non_negative_f64_str(raw, Some(row_num), "last_price") {
                Ok(v) => Some(v),
                Err(issue) => {
                    parse_issues.push(issue);
                    None
                }
            },
            None => None,
        };

        let change_bps = match parse_optional_change_bps_str(
            get(row, "change_bps").as_deref(),
            Some(row_num),
            "change_bps",
        ) {
            Ok(v) => v,
            Err(issue) => {
                parse_issues.push(issue);
                None
            }
        };

        normalized_rows.push(NormalizedHoldingRow {
            symbol,
            name,
            asset_class,
            shares,
            market_value,
            last_price,
            change_bps,
            currency,
            as_of,
            row_index: row_num,
        });
    }

    if !parse_issues.is_empty() {
        return Err(IngestError::ValidationFailed {
            issues: parse_issues,
        });
    }

    finalize_portfolio_book(normalized_rows, options)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPortfolioJson {
    as_of: String,
    currency: String,
    holdings: Vec<RawHoldingJson>,
    #[serde(default)]
    target_mix: Option<RawTargetMixJson>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawHoldingJson {
    symbol: String,
    #[serde(default)]
    name: Option<String>,
    asset_class: String,
    #[serde(default)]
    quantity: Option<f64>,
    #[serde(default)]
    shares: Option<f64>,
    #[serde(default)]
    market_value: Option<f64>,
    #[serde(default)]
    last_price: Option<f64>,
    #[serde(default)]
    change_bps: Option<i64>,
    #[serde(default)]
    currency: Option<String>,
    #[serde(default)]
    as_of: Option<String>,
}

/// Parses and validates a local portfolio JSON payload with strict closed-schema checking.
pub fn parse_portfolio_json(
    json_text: &str,
    options: &PortfolioIngestOptions,
) -> Result<ValidatedPortfolioBook, IngestError> {
    if json_text.len() > options.max_bytes {
        return Err(IngestError::PayloadTooLarge {
            max_bytes: options.max_bytes,
            actual_bytes: json_text.len(),
        });
    }

    let raw: RawPortfolioJson =
        serde_json::from_str(json_text).map_err(|error| IngestError::MalformedJson {
            message: error.to_string(),
        })?;

    let mut issues = Vec::new();
    let mut normalized_rows = Vec::with_capacity(raw.holdings.len());

    for (idx, item) in raw.holdings.into_iter().enumerate() {
        let row_num = idx + 1;
        if item.quantity.is_some() && item.shares.is_some() {
            issues.push(ValidationIssue {
                field: format!("holdings[{idx}].quantity"),
                row: Some(row_num),
                code: "ambiguous_field".to_string(),
                message: "holding must not specify both 'quantity' and 'shares'".to_string(),
            });
            continue;
        }
        let asset_class = match parse_asset_class(
            &item.asset_class,
            Some(row_num),
            &format!("holdings[{idx}].asset_class"),
        ) {
            Ok(ac) => ac,
            Err(issue) => {
                issues.push(issue);
                continue;
            }
        };

        normalized_rows.push(NormalizedHoldingRow {
            symbol: item.symbol,
            name: item.name.unwrap_or_default(),
            asset_class,
            shares: item.quantity.or(item.shares),
            market_value: item.market_value,
            last_price: item.last_price,
            change_bps: item.change_bps,
            currency: item.currency.unwrap_or_else(|| raw.currency.clone()),
            as_of: item.as_of.unwrap_or_else(|| raw.as_of.clone()),
            row_index: row_num,
        });
    }

    if !issues.is_empty() {
        return Err(IngestError::ValidationFailed { issues });
    }

    let mut book = finalize_portfolio_book(normalized_rows, options)?;
    if let Some(raw_target) = raw.target_mix {
        let target = ValidatedTargetMix::new(
            raw_target.equity_pct,
            raw_target.fixed_income_pct,
            raw_target.cash_pct,
        )?;
        book = book.with_target_mix(target)?;
    }
    Ok(book)
}

/// Reads and validates a portfolio CSV or JSON file from disk with symlink and byte-cap checks.
pub fn ingest_portfolio_file(
    path: &Path,
    options: &PortfolioIngestOptions,
) -> Result<ValidatedPortfolioBook, IngestError> {
    let format = PortfolioIngestFormat::from_path(path)?;
    let text = read_bounded_utf8_file(path, options.allowed_root.as_deref(), options.max_bytes)?;
    match format {
        PortfolioIngestFormat::Csv => parse_portfolio_csv(&text, options),
        PortfolioIngestFormat::Json => parse_portfolio_json(&text, options),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTargetMixJson {
    equity_pct: f64,
    fixed_income_pct: f64,
    cash_pct: f64,
}

/// Parses and validates a target-mix JSON file (`equity_pct + fixed_income_pct + cash_pct == 100.0 ± 0.1`).
pub fn parse_target_mix_json(
    json_text: &str,
    max_bytes: usize,
) -> Result<ValidatedTargetMix, IngestError> {
    if json_text.len() > max_bytes {
        return Err(IngestError::PayloadTooLarge {
            max_bytes,
            actual_bytes: json_text.len(),
        });
    }
    let raw: RawTargetMixJson =
        serde_json::from_str(json_text).map_err(|error| IngestError::MalformedJson {
            message: error.to_string(),
        })?;
    ValidatedTargetMix::new(raw.equity_pct, raw.fixed_income_pct, raw.cash_pct)
}

/// Parses and validates a target-mix CSV file (`equity_pct,fixed_income_pct,cash_pct` single row).
pub fn parse_target_mix_csv(
    csv_text: &str,
    max_bytes: usize,
) -> Result<ValidatedTargetMix, IngestError> {
    if csv_text.len() > max_bytes {
        return Err(IngestError::PayloadTooLarge {
            max_bytes,
            actual_bytes: csv_text.len(),
        });
    }
    let (headers, rows) = parse_rfc4180_csv(csv_text)?;
    let col_map: BTreeMap<&str, usize> = headers
        .iter()
        .enumerate()
        .map(|(idx, name)| (name.as_str(), idx))
        .collect();

    let mut issues = Vec::new();
    for header in &headers {
        if !matches!(
            header.as_str(),
            "equity_pct" | "fixed_income_pct" | "cash_pct"
        ) {
            issues.push(ValidationIssue {
                field: header.clone(),
                row: Some(1),
                code: "unknown_column".to_string(),
                message: format!("unknown target-mix CSV column {header:?}"),
            });
        }
    }
    for required in ["equity_pct", "fixed_income_pct", "cash_pct"] {
        if !col_map.contains_key(required) {
            issues.push(ValidationIssue {
                field: required.to_string(),
                row: Some(1),
                code: "missing_column".to_string(),
                message: format!("required target-mix CSV column {required:?} is missing"),
            });
        }
    }
    if !issues.is_empty() {
        return Err(IngestError::ValidationFailed { issues });
    }
    if rows.len() != 1 {
        return Err(IngestError::ValidationFailed {
            issues: vec![ValidationIssue {
                field: "target_mix".to_string(),
                row: None,
                code: "invalid_row_count".to_string(),
                message: format!(
                    "target-mix CSV must contain exactly 1 data row, found {}",
                    rows.len()
                ),
            }],
        });
    }

    let row = &rows[0];
    let mut num_issues = Vec::new();
    let eq = parse_non_negative_f64_str(&row[col_map["equity_pct"]], Some(2), "equity_pct")
        .unwrap_or_else(|e| {
            num_issues.push(e);
            0.0
        });
    let fi = parse_non_negative_f64_str(
        &row[col_map["fixed_income_pct"]],
        Some(2),
        "fixed_income_pct",
    )
    .unwrap_or_else(|e| {
        num_issues.push(e);
        0.0
    });
    let cash = parse_non_negative_f64_str(&row[col_map["cash_pct"]], Some(2), "cash_pct")
        .unwrap_or_else(|e| {
            num_issues.push(e);
            0.0
        });
    if !num_issues.is_empty() {
        return Err(IngestError::ValidationFailed { issues: num_issues });
    }

    ValidatedTargetMix::new(eq, fi, cash)
}

/// Reads and validates a target-mix CSV or JSON file from disk.
pub fn ingest_target_mix_file(
    path: &Path,
    options: &PortfolioIngestOptions,
) -> Result<ValidatedTargetMix, IngestError> {
    let format = PortfolioIngestFormat::from_path(path)?;
    let text = read_bounded_utf8_file(path, options.allowed_root.as_deref(), options.max_bytes)?;
    match format {
        PortfolioIngestFormat::Csv => parse_target_mix_csv(&text, options.max_bytes),
        PortfolioIngestFormat::Json => parse_target_mix_json(&text, options.max_bytes),
    }
}

fn compute_book_digest(
    as_of: &str,
    currency: &str,
    valued: &ValuedPortfolio,
    target_mix: Option<&ValidatedTargetMix>,
    watchlist: Option<&ValidatedWatchlist>,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"terminalq-live-book-v1\n");
    hasher.update(as_of.as_bytes());
    hasher.update(b"\n");
    hasher.update(currency.as_bytes());
    hasher.update(b"\n");
    let mut sorted_holdings: Vec<_> = valued.holdings.iter().collect();
    sorted_holdings.sort_by(|a, b| a.symbol.cmp(&b.symbol));
    for h in sorted_holdings {
        hasher.update(h.symbol.as_bytes());
        hasher.update(b"|");
        hasher.update(h.market_value_cents.to_le_bytes());
        hasher.update(b"|");
        hasher.update([u8::from(h.cap_eligible)]);
        hasher.update(b"\n");
    }
    if let Some(tm) = target_mix {
        hasher.update(b"target_mix:");
        hasher.update(
            format!(
                "{:.4},{:.4},{:.4}\n",
                tm.equity_pct, tm.fixed_income_pct, tm.cash_pct
            )
            .as_bytes(),
        );
    }
    if let Some(wl) = watchlist {
        hasher.update(b"watchlist:");
        hasher.update(wl.content_sha256.as_bytes());
        hasher.update(b"\n");
    }
    hex_lower(&hasher.finalize())
}

pub(crate) fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(out, "{byte:02x}");
    }
    out
}
