//! Strict pure-Rust RFC 4180 CSV and JSON ingestion for local portfolios and
//! target-mix allocations, feeding validated books directly into
//! `terminalq-finance`.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::fs::OpenOptions;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use chrono::{DateTime, NaiveDate, Utc};
use serde::de::{DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};
use terminalq_finance::{
    AssetClass, CapEvaluation, FinanceError, HoldingInput, PortfolioDrift, RiskBand, TargetMix,
    ValuedPortfolio, apply_cap_policy, compute_portfolio_drift, currency_minor_unit_scale,
    value_portfolio,
};
use thiserror::Error;

use crate::DEFAULT_MAX_PAYLOAD_BYTES;
use crate::fx::{FxError, FxRateProvider};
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

    /// Returns `true` when ingestion failed exclusively because a required live
    /// FX rate was unavailable (HTTP `503` per PRD-09 D004).
    pub fn is_fx_rate_unavailable(&self) -> bool {
        match self {
            Self::ValidationFailed { issues } => {
                !issues.is_empty() && issues.iter().all(|i| i.code == "fx_rate_unavailable")
            }
            _ => false,
        }
    }

    /// Canonical HTTP status code for this ingestion error:
    /// - `413` for payload size violations
    /// - `503` when ingestion fails closed due to an unavailable live FX rate
    /// - `400` for malformed payloads, unsupported currencies, and validation failures
    pub fn http_status(&self) -> u16 {
        match self {
            Self::PayloadTooLarge { .. } => 413,
            _ if self.is_fx_rate_unavailable() => 503,
            _ => 400,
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
    /// without traversing any symlink, hard link, or `..` segment.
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
///
/// Fields are encapsulated and validated on both construction and deserialization
/// so invalid target mixes cannot be represented or trigger arithmetic panics.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "RawValidatedTargetMix")]
pub struct ValidatedTargetMix {
    equity_pct: f64,
    fixed_income_pct: f64,
    cash_pct: f64,
    sum_pct: f64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawValidatedTargetMix {
    equity_pct: f64,
    fixed_income_pct: f64,
    cash_pct: f64,
    #[serde(default)]
    sum_pct: Option<f64>,
}

impl TryFrom<RawValidatedTargetMix> for ValidatedTargetMix {
    type Error = IngestError;

    fn try_from(raw: RawValidatedTargetMix) -> Result<Self, Self::Error> {
        let validated = Self::new(raw.equity_pct, raw.fixed_income_pct, raw.cash_pct)?;
        if let Some(declared_sum) = raw.sum_pct {
            if !declared_sum.is_finite() || (declared_sum - validated.sum_pct).abs() > 1e-6 {
                return Err(IngestError::ValidationFailed {
                    issues: vec![ValidationIssue {
                        field: "sum_pct".to_string(),
                        row: None,
                        code: "inconsistent_target_mix_sum".to_string(),
                        message: format!(
                            "declared sum_pct ({declared_sum}) does not match component sum ({})",
                            validated.sum_pct
                        ),
                    }],
                });
            }
        }
        Ok(validated)
    }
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
            equity_pct: normalize_zero(equity_pct),
            fixed_income_pct: normalize_zero(fixed_income_pct),
            cash_pct: normalize_zero(cash_pct),
            sum_pct: normalize_zero(sum_pct),
        })
    }

    pub const fn equity_pct(self) -> f64 {
        self.equity_pct
    }

    pub const fn fixed_income_pct(self) -> f64 {
        self.fixed_income_pct
    }

    pub const fn cash_pct(self) -> f64 {
        self.cash_pct
    }

    pub const fn sum_pct(self) -> f64 {
        self.sum_pct
    }

    /// Converts to `terminalq-finance`'s integer `TargetMix` summing to exact `100%`
    /// using deterministic largest-remainder rounding.
    pub fn to_finance_target_mix(self) -> TargetMix {
        let scale = 100.0 / self.sum_pct;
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
            .expect("validated target mix always scales to sum 100")
    }
}

fn serialize_openapi_asset_class<S>(
    asset_class: &AssetClass,
    serializer: S,
) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    let wire = match asset_class {
        AssetClass::SingleNameEquity => "single_name_equity",
        AssetClass::BroadMarketEtf => "equity_etf",
        AssetClass::FixedIncomeEtf => "fixed_income_etf",
        AssetClass::Cash => "cash",
    };
    serializer.serialize_str(wire)
}

fn deserialize_openapi_asset_class<'de, D>(deserializer: D) -> Result<AssetClass, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    match raw.trim().to_ascii_lowercase().as_str() {
        "single_name_equity" | "singlenameequity" => Ok(AssetClass::SingleNameEquity),
        "equity_etf" | "broad_market_etf" | "broadmarketetf" => Ok(AssetClass::BroadMarketEtf),
        "fixed_income_etf" | "fixedincomeetf" | "bond" => Ok(AssetClass::FixedIncomeEtf),
        "cash" => Ok(AssetClass::Cash),
        other => Err(serde::de::Error::custom(format!(
            "invalid PortfolioAssetClass {other:?}"
        ))),
    }
}

/// Contract-aligned imported holding view matching `PortfolioImportedHolding`
/// in `contracts/openapi.yaml`, including optional FX normalization provenance
/// populated exclusively when a holding's original currency differed from the
/// portfolio base currency.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PortfolioImportedHolding {
    pub symbol: String,
    pub name: String,
    #[serde(
        serialize_with = "serialize_openapi_asset_class",
        deserialize_with = "deserialize_openapi_asset_class"
    )]
    pub asset_class: AssetClass,
    pub cap_eligible: bool,
    pub quantity: f64,
    pub market_value: f64,
    pub market_value_display: String,
    pub weight_pct: f64,
    pub weight_display: String,
    pub currency: String,
    pub cost_basis: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sector: Option<String>,
    pub flags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_currency: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_market_value: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fx_rate_applied: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fx_as_of: Option<String>,
}

/// Fully validated local portfolio book paired with exact `terminalq-finance` outputs,
/// preserved fractional share quantities, and optional mixed-currency FX provenance.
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
    /// Returns normalized imported holdings with currency set to the portfolio
    /// base `currency` and optional FX provenance fields populated only for
    /// cross-currency normalized positions.
    pub fn imported_holdings(&self) -> Vec<PortfolioImportedHolding> {
        self.valued_portfolio
            .holdings
            .iter()
            .map(|h| PortfolioImportedHolding {
                symbol: h.symbol.clone(),
                name: h.name.clone(),
                asset_class: h.asset_class,
                cap_eligible: h.cap_eligible,
                quantity: h.shares.unwrap_or(0.0),
                market_value: h.market_value,
                market_value_display: h.market_value_display.clone(),
                weight_pct: h.weight_pct,
                weight_display: h.weight_display.clone(),
                currency: self.currency.clone(),
                cost_basis: h.cost_basis,
                sector: h.sector.clone(),
                flags: h.flags.clone(),
                source_currency: h.source_currency.clone(),
                source_market_value: h.source_market_value,
                fx_rate_applied: h.fx_rate_applied,
                fx_as_of: h.fx_as_of.clone(),
            })
            .collect()
    }

    /// Returns `true` when any holding in this book carries cross-currency FX provenance.
    pub fn has_fx_provenance(&self) -> bool {
        self.valued_portfolio
            .holdings
            .iter()
            .any(|h| h.source_currency.is_some())
    }

    /// Recomputes the legacy `v2` SHA-256 content digest (`terminalq-live-book-v2`)
    /// used exclusively for backwards-compatible idempotent retry matching against
    /// historical pre-FX/pre-fractional-share store records.
    pub fn recompute_content_sha256_v2(&self) -> String {
        compute_book_digest_v2(
            &self.as_of,
            &self.currency,
            &self.valued_portfolio,
            self.cap_evaluation.risk_band,
            self.target_mix.as_ref(),
            self.watchlist.as_ref(),
        )
    }

    /// Attaches a validated target mix, computes exact drift via `terminalq-finance`,
    /// and updates the canonical content digest.
    pub fn with_target_mix(mut self, target_mix: ValidatedTargetMix) -> Result<Self, IngestError> {
        let finance_target = target_mix.to_finance_target_mix();
        let drift = compute_portfolio_drift(&self.valued_portfolio, finance_target)?;
        self.target_mix = Some(target_mix);
        self.drift = Some(drift);
        self.content_sha256 = self.recompute_content_sha256();
        Ok(self)
    }

    /// Attaches a validated watchlist and updates the canonical content digest.
    pub fn with_watchlist(mut self, watchlist: ValidatedWatchlist) -> Self {
        self.watchlist = Some(watchlist);
        self.content_sha256 = self.recompute_content_sha256();
        self
    }

    /// Recomputes the canonical SHA-256 content digest over all semantic fields
    /// of this book, target mix, risk band, and watchlist.
    pub fn recompute_content_sha256(&self) -> String {
        compute_book_digest(
            &self.as_of,
            &self.currency,
            &self.valued_portfolio,
            self.cap_evaluation.risk_band,
            self.target_mix.as_ref(),
            self.watchlist.as_ref(),
        )
    }
}

/// Strictly validates that a JSON document contains no duplicate object keys at
/// any nesting depth and has no trailing non-whitespace tokens.
pub(crate) fn reject_duplicate_json_keys(json_text: &str) -> Result<(), IngestError> {
    struct NoDupValue;

    impl<'de> DeserializeSeed<'de> for NoDupValue {
        type Value = ();

        fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
        where
            D: Deserializer<'de>,
        {
            deserializer.deserialize_any(NoDupVisitor)
        }
    }

    struct NoDupVisitor;

    impl<'de> Visitor<'de> for NoDupVisitor {
        type Value = ();

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("any valid JSON value without duplicate object keys")
        }

        fn visit_bool<E>(self, _v: bool) -> Result<(), E> {
            Ok(())
        }
        fn visit_i64<E>(self, _v: i64) -> Result<(), E> {
            Ok(())
        }
        fn visit_u64<E>(self, _v: u64) -> Result<(), E> {
            Ok(())
        }
        fn visit_f64<E>(self, _v: f64) -> Result<(), E> {
            Ok(())
        }
        fn visit_str<E>(self, _v: &str) -> Result<(), E> {
            Ok(())
        }
        fn visit_string<E>(self, _v: String) -> Result<(), E> {
            Ok(())
        }
        fn visit_none<E>(self) -> Result<(), E> {
            Ok(())
        }
        fn visit_unit<E>(self) -> Result<(), E> {
            Ok(())
        }

        fn visit_seq<A>(self, mut seq: A) -> Result<(), A::Error>
        where
            A: SeqAccess<'de>,
        {
            while seq.next_element_seed(NoDupValue)?.is_some() {}
            Ok(())
        }

        fn visit_map<A>(self, mut map: A) -> Result<(), A::Error>
        where
            A: MapAccess<'de>,
        {
            let mut seen = HashSet::new();
            while let Some(key) = map.next_key::<String>()? {
                if let Some(dup) = seen.replace(key) {
                    return Err(serde::de::Error::custom(format!(
                        "duplicate JSON object key: {dup:?}"
                    )));
                }
                map.next_value_seed(NoDupValue)?;
            }
            Ok(())
        }
    }

    let mut de = serde_json::Deserializer::from_str(json_text);
    NoDupValue
        .deserialize(&mut de)
        .map_err(|error| IngestError::MalformedJson {
            message: error.to_string(),
        })?;
    de.end().map_err(|error| IngestError::MalformedJson {
        message: error.to_string(),
    })
}

/// Reads a UTF-8 file with strict size limits, `O_NOFOLLOW`/`nlink == 1`,
/// `(dev, ino)` continuity, and symlink-escape protection.
pub fn read_bounded_utf8_file(
    path: &Path,
    allowed_root: Option<&Path>,
    max_bytes: usize,
) -> Result<String, IngestError> {
    let pre_meta = validate_path_no_symlink_escape(path, allowed_root)?;

    let mut open_opts = OpenOptions::new();
    open_opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open_opts.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }

    let mut file = open_opts.open(path).map_err(|error| {
        #[cfg(unix)]
        if error.raw_os_error() == Some(libc::ELOOP) {
            return IngestError::SymlinkEscape {
                path: path.to_path_buf(),
                reason: "O_NOFOLLOW rejected symlink target".to_string(),
            };
        }
        IngestError::Io {
            path: path.to_path_buf(),
            reason: error.to_string(),
        }
    })?;

    let opened_meta = file.metadata().map_err(|error| IngestError::Io {
        path: path.to_path_buf(),
        reason: error.to_string(),
    })?;
    validate_regular_single_link(path, &opened_meta)?;
    ensure_same_file_identity(path, &pre_meta, &opened_meta)?;

    if opened_meta.len() > max_bytes as u64 {
        let actual_bytes = usize::try_from(opened_meta.len()).unwrap_or(usize::MAX);
        return Err(IngestError::PayloadTooLarge {
            max_bytes,
            actual_bytes,
        });
    }

    let cap = (max_bytes as u64).saturating_add(1);
    let mut bytes = Vec::with_capacity(
        usize::try_from(opened_meta.len())
            .unwrap_or(0)
            .min(max_bytes),
    );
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

    // Re-check path safety and file identity after reading to narrow TOCTOU windows.
    let post_meta = validate_path_no_symlink_escape(path, allowed_root)?;
    ensure_same_file_identity(path, &opened_meta, &post_meta)?;

    String::from_utf8(bytes).map_err(|error| IngestError::InvalidUtf8 {
        message: error.utf8_error().to_string(),
    })
}

fn validate_regular_single_link(path: &Path, meta: &std::fs::Metadata) -> Result<(), IngestError> {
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
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() != 1 {
            return Err(IngestError::SymlinkEscape {
                path: path.to_path_buf(),
                reason: format!(
                    "hard-linked files are forbidden (link count = {})",
                    meta.nlink()
                ),
            });
        }
    }
    Ok(())
}

fn ensure_same_file_identity(
    path: &Path,
    left: &std::fs::Metadata,
    right: &std::fs::Metadata,
) -> Result<(), IngestError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if left.dev() != right.dev() || left.ino() != right.ino() {
            return Err(IngestError::SymlinkEscape {
                path: path.to_path_buf(),
                reason: "file identity changed during bounded read".to_string(),
            });
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (path, left, right);
    }
    Ok(())
}

fn validate_path_no_symlink_escape(
    path: &Path,
    allowed_root: Option<&Path>,
) -> Result<std::fs::Metadata, IngestError> {
    // Unconditionally forbid parent-directory traversal ('..') regardless of allowed_root.
    for component in path.components() {
        if matches!(component, Component::ParentDir) {
            return Err(IngestError::SymlinkEscape {
                path: path.to_path_buf(),
                reason: "parent directory traversal ('..') is forbidden".to_string(),
            });
        }
    }

    let meta = std::fs::symlink_metadata(path).map_err(|error| IngestError::Io {
        path: path.to_path_buf(),
        reason: error.to_string(),
    })?;
    validate_regular_single_link(path, &meta)?;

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

        let cwd = if !path.is_absolute() || !root.is_absolute() {
            Some(std::env::current_dir().map_err(|error| IngestError::Io {
                path: path.to_path_buf(),
                reason: error.to_string(),
            })?)
        } else {
            None
        };
        let abs_path = if path.is_absolute() {
            path.to_path_buf()
        } else {
            cwd.as_ref().expect("cwd loaded").join(path)
        };
        let abs_root = if root.is_absolute() {
            root.to_path_buf()
        } else {
            cwd.as_ref().expect("cwd loaded").join(root)
        };

        let canonical_file = std::fs::canonicalize(&abs_path).map_err(|error| IngestError::Io {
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

        // Walk every component of the relative path inside allowed_root using
        // the non-canonicalized prefix so symlinked subdirectories cannot slip
        // past mismatched lexical forms (e.g. relative vs absolute paths).
        let rel_under_root = abs_path
            .strip_prefix(&abs_root)
            .or_else(|_| abs_path.strip_prefix(&canonical_root))
            .map_err(|_| IngestError::SymlinkEscape {
                path: path.to_path_buf(),
                reason: format!(
                    "path does not lie lexically under allowed root {}",
                    canonical_root.display()
                ),
            })?;

        let mut cursor = canonical_root;
        for component in rel_under_root.components() {
            if matches!(component, Component::CurDir) {
                continue;
            }
            cursor.push(component.as_os_str());
            let step_meta =
                std::fs::symlink_metadata(&cursor).map_err(|error| IngestError::Io {
                    path: cursor.clone(),
                    reason: error.to_string(),
                })?;
            if step_meta.file_type().is_symlink() {
                return Err(IngestError::SymlinkEscape {
                    path: cursor,
                    reason: "intermediate path component is a symlink".to_string(),
                });
            }
        }
    } else {
        // Without an explicit allowed_root, walk every component of the provided
        // path to ensure neither the target nor any intermediate segment is a symlink.
        let mut cursor = PathBuf::new();
        for component in path.components() {
            cursor.push(component.as_os_str());
            if matches!(
                component,
                Component::RootDir | Component::Prefix(_) | Component::CurDir
            ) {
                continue;
            }
            let step_meta =
                std::fs::symlink_metadata(&cursor).map_err(|error| IngestError::Io {
                    path: cursor.clone(),
                    reason: error.to_string(),
                })?;
            if step_meta.file_type().is_symlink() {
                return Err(IngestError::SymlinkEscape {
                    path: cursor,
                    reason: "path component is a symlink".to_string(),
                });
            }
        }
    }

    Ok(meta)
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
        "broad_market_etf" | "broadmarketetf" | "equity_etf" => Ok(AssetClass::BroadMarketEtf),
        "fixed_income_etf" | "fixedincomeetf" | "bond" => Ok(AssetClass::FixedIncomeEtf),
        "cash" => Ok(AssetClass::Cash),
        other => Err(ValidationIssue {
            field: field.to_string(),
            row,
            code: "invalid_asset_class".to_string(),
            message: format!(
                "unknown asset_class {other:?}; expected one of single_name_equity, equity_etf, broad_market_etf, fixed_income_etf, bond, cash"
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

fn amount_to_minor_units(
    value: f64,
    currency: &str,
    row: Option<usize>,
    field: &str,
) -> Result<i64, ValidationIssue> {
    let value = validate_non_negative_f64(value, row, field)?;
    let scale = currency_minor_unit_scale(currency) as f64;
    let scaled = (value * scale).round();
    // In IEEE 754 f64, `i64::MAX as f64 == 2^63`, which is the exact first
    // unrepresentable i64 value; reject `>=` so conversion never saturates.
    if !scaled.is_finite() || scaled >= (i64::MAX as f64) {
        return Err(ValidationIssue {
            field: field.to_string(),
            row,
            code: "numeric_overflow".to_string(),
            message: format!("{field} value {value} overflows integer minor units for {currency}"),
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

struct NormalizedHoldingRow {
    symbol: String,
    name: String,
    asset_class: AssetClass,
    shares: Option<f64>,
    market_value: Option<f64>,
    last_price: Option<f64>,
    cost_basis: Option<f64>,
    sector: Option<String>,
    change_bps: Option<i64>,
    currency: Option<String>,
    as_of: Option<String>,
    row_index: usize,
}

enum Stage1Valuation {
    SameCurrency {
        mv_cents: i64,
        lp_cents: Option<i64>,
        cb_cents: Option<i64>,
    },
    CrossCurrency {
        holding_currency: String,
        raw_source_mv: f64,
        raw_last_price: Option<f64>,
        raw_cost_basis: Option<f64>,
    },
}

struct ValidatedRowStage1 {
    symbol: String,
    display_name: String,
    asset_class: AssetClass,
    shares: Option<f64>,
    sector: Option<String>,
    change_bps: Option<i64>,
    valuation: Stage1Valuation,
    row_index: usize,
}

fn finalize_portfolio_book(
    rows: Vec<NormalizedHoldingRow>,
    options: &PortfolioIngestOptions,
    expected_currency: Option<String>,
    expected_as_of: Option<String>,
    fx_provider: Option<&dyn FxRateProvider>,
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
    let mut book_currency: Option<String> = expected_currency;
    let mut book_as_of: Option<String> = expected_as_of;
    let mut validated_rows: Vec<ValidatedRowStage1> = Vec::with_capacity(rows.len());

    // Phase 1: Validate syntax, symbols, duplicates, currencies, as_of dates, and numeric bounds.
    // Same-currency rows convert to integer minor units once here; cross-currency rows retain
    // raw validated f64 values so Phase 2 performs a single FX multiplication and rounding step.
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

        let mut validated_row_currency: Option<String> = None;
        if let Some(ref row_currency) = row.currency {
            match validate_currency(row_currency, r, "currency") {
                Ok(curr) => {
                    if let Some(ref existing) = book_currency {
                        if existing != &curr && fx_provider.is_none() {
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
                        book_currency = Some(curr.clone());
                    }
                    validated_row_currency = Some(curr);
                }
                Err(issue) => issues.push(issue),
            }
        }

        if let Some(ref row_as_of) = row.as_of {
            match validate_as_of(row_as_of, options.reference_now, r, "as_of") {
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
        }

        let effective_base_ccy = book_currency.as_deref().unwrap_or("USD");
        let effective_row_ccy = validated_row_currency
            .as_deref()
            .unwrap_or(effective_base_ccy);
        let is_same_currency = effective_row_ccy == effective_base_ccy;

        let mut row_numeric_error = false;
        let validated_shares = match row.shares {
            Some(s) => match validate_non_negative_f64(s, r, "quantity") {
                Ok(v) => Some(normalize_zero(v)),
                Err(issue) => {
                    issues.push(issue);
                    row_numeric_error = true;
                    None
                }
            },
            None => None,
        };

        let display_name = if row.name.trim().is_empty() {
            symbol.clone()
        } else {
            row.name.trim().to_string()
        };
        let normalized_sector = row
            .sector
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        if is_same_currency {
            let lp_cents = match row.last_price {
                Some(p) => match amount_to_minor_units(p, effective_base_ccy, r, "last_price") {
                    Ok(c) => Some(c),
                    Err(issue) => {
                        issues.push(issue);
                        row_numeric_error = true;
                        None
                    }
                },
                None => None,
            };
            let cb_cents = match row.cost_basis {
                Some(cb) => match amount_to_minor_units(cb, effective_base_ccy, r, "cost_basis") {
                    Ok(c) => Some(c),
                    Err(issue) => {
                        issues.push(issue);
                        None
                    }
                },
                None => None,
            };
            let mv_cents = match row.market_value {
                Some(mv) => {
                    match amount_to_minor_units(mv, effective_base_ccy, r, "market_value") {
                        Ok(c) => Some(c),
                        Err(issue) => {
                            issues.push(issue);
                            None
                        }
                    }
                }
                None if row_numeric_error => None,
                None => match (validated_shares, lp_cents, row.last_price) {
                    (Some(qty), Some(_), Some(price)) => {
                        match amount_to_minor_units(
                            qty * price,
                            effective_base_ccy,
                            r,
                            "market_value",
                        ) {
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

            if let Some(mv_cents) = mv_cents {
                validated_rows.push(ValidatedRowStage1 {
                    symbol,
                    display_name,
                    asset_class: row.asset_class,
                    shares: validated_shares,
                    sector: normalized_sector,
                    change_bps: row.change_bps,
                    valuation: Stage1Valuation::SameCurrency {
                        mv_cents,
                        lp_cents,
                        cb_cents,
                    },
                    row_index: row.row_index,
                });
            }
        } else {
            let raw_last_price = match row.last_price {
                Some(p) => match validate_non_negative_f64(p, r, "last_price") {
                    Ok(v) => Some(normalize_zero(v)),
                    Err(issue) => {
                        issues.push(issue);
                        row_numeric_error = true;
                        None
                    }
                },
                None => None,
            };
            let raw_cost_basis = match row.cost_basis {
                Some(cb) => match validate_non_negative_f64(cb, r, "cost_basis") {
                    Ok(v) => Some(normalize_zero(v)),
                    Err(issue) => {
                        issues.push(issue);
                        None
                    }
                },
                None => None,
            };
            let raw_source_mv = match row.market_value {
                Some(mv) => match validate_non_negative_f64(mv, r, "market_value") {
                    Ok(v) => Some(normalize_zero(v)),
                    Err(issue) => {
                        issues.push(issue);
                        None
                    }
                },
                None if row_numeric_error => None,
                None => match (validated_shares, raw_last_price) {
                    (Some(qty), Some(price)) => {
                        match validate_non_negative_f64(qty * price, r, "market_value") {
                            Ok(v) => Some(normalize_zero(v)),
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

            if let Some(raw_source_mv) = raw_source_mv {
                validated_rows.push(ValidatedRowStage1 {
                    symbol,
                    display_name,
                    asset_class: row.asset_class,
                    shares: validated_shares,
                    sector: normalized_sector,
                    change_bps: row.change_bps,
                    valuation: Stage1Valuation::CrossCurrency {
                        holding_currency: effective_row_ccy.to_string(),
                        raw_source_mv,
                        raw_last_price,
                        raw_cost_basis,
                    },
                    row_index: row.row_index,
                });
            }
        }
    }

    if !issues.is_empty() {
        return Err(IngestError::ValidationFailed { issues });
    }

    let as_of = book_as_of.expect("non-empty validated rows always yield as_of");
    let currency = book_currency.expect("non-empty validated rows always yield currency");

    // Phase 2: Normalize cross-currency holdings deterministically into the base currency
    // in a single multiply-and-round pass (zero double-rounding; same-currency rows reuse
    // Phase 1 integer minor units directly).
    let mut fx_issues = Vec::new();
    let mut inputs: Vec<HoldingInput> = Vec::with_capacity(validated_rows.len());

    for row in validated_rows {
        let r = Some(row.row_index);
        match row.valuation {
            Stage1Valuation::SameCurrency {
                mv_cents,
                lp_cents,
                cb_cents,
            } => {
                inputs.push(HoldingInput {
                    symbol: row.symbol,
                    name: row.display_name,
                    asset_class: row.asset_class,
                    shares: row.shares,
                    market_value_cents: mv_cents,
                    last_price_cents: lp_cents,
                    change_bps: row.change_bps,
                    cost_basis_cents: cb_cents,
                    sector: row.sector,
                    source_currency: None,
                    source_market_value: None,
                    fx_rate_applied: None,
                    fx_as_of: None,
                });
            }
            Stage1Valuation::CrossCurrency {
                holding_currency,
                raw_source_mv,
                raw_last_price,
                raw_cost_basis,
            } => {
                let Some(provider) = fx_provider else {
                    fx_issues.push(ValidationIssue {
                        field: "currency".to_string(),
                        row: r,
                        code: "mixed_currency".to_string(),
                        message: format!(
                            "mixed currencies in portfolio: expected {currency}, found {holding_currency}"
                        ),
                    });
                    continue;
                };

                let quote = match provider.rate(&holding_currency, &currency, Some(&as_of)) {
                    Ok(q) => q,
                    Err(FxError::UnsupportedCurrency { currency: bad_ccy }) => {
                        fx_issues.push(ValidationIssue {
                            field: "currency".to_string(),
                            row: r,
                            code: "unsupported_currency".to_string(),
                            message: format!(
                                "unsupported ISO 4217 currency for FX normalization: {bad_ccy}"
                            ),
                        });
                        continue;
                    }
                    Err(FxError::InvalidAsOf { as_of: bad_as_of }) => {
                        fx_issues.push(ValidationIssue {
                            field: "as_of".to_string(),
                            row: r,
                            code: "invalid_as_of".to_string(),
                            message: format!("invalid FX as_of date: {bad_as_of:?}"),
                        });
                        continue;
                    }
                    Err(FxError::RateUnavailable {
                        from_currency,
                        to_currency,
                        reason,
                    }) => {
                        fx_issues.push(ValidationIssue {
                            field: "currency".to_string(),
                            row: r,
                            code: "fx_rate_unavailable".to_string(),
                            message: format!(
                                "FX rate unavailable for {from_currency}->{to_currency}: {reason}"
                            ),
                        });
                        continue;
                    }
                };

                if !quote.rate.is_finite() || quote.rate <= 0.0 {
                    fx_issues.push(ValidationIssue {
                        field: "currency".to_string(),
                        row: r,
                        code: "fx_rate_unavailable".to_string(),
                        message: format!(
                            "FX provider returned invalid rate {} for {holding_currency}->{currency}",
                            quote.rate
                        ),
                    });
                    continue;
                }

                let mv_cents = match amount_to_minor_units(
                    raw_source_mv * quote.rate,
                    &currency,
                    r,
                    "market_value",
                ) {
                    Ok(c) => c,
                    Err(issue) => {
                        fx_issues.push(issue);
                        continue;
                    }
                };
                let lp_cents = match raw_last_price {
                    Some(p) => {
                        match amount_to_minor_units(p * quote.rate, &currency, r, "last_price") {
                            Ok(c) => Some(c),
                            Err(issue) => {
                                fx_issues.push(issue);
                                continue;
                            }
                        }
                    }
                    None => None,
                };
                let cb_cents = match raw_cost_basis {
                    Some(cb) => {
                        match amount_to_minor_units(cb * quote.rate, &currency, r, "cost_basis") {
                            Ok(c) => Some(c),
                            Err(issue) => {
                                fx_issues.push(issue);
                                continue;
                            }
                        }
                    }
                    None => None,
                };

                inputs.push(HoldingInput {
                    symbol: row.symbol,
                    name: row.display_name,
                    asset_class: row.asset_class,
                    shares: row.shares,
                    market_value_cents: mv_cents,
                    last_price_cents: lp_cents,
                    change_bps: row.change_bps,
                    cost_basis_cents: cb_cents,
                    sector: row.sector,
                    source_currency: Some(holding_currency),
                    source_market_value: Some(normalize_zero(raw_source_mv)),
                    fx_rate_applied: Some(quote.rate),
                    fx_as_of: Some(quote.as_of),
                });
            }
        }
    }

    if !fx_issues.is_empty() {
        return Err(IngestError::ValidationFailed { issues: fx_issues });
    }

    let mut valued_portfolio = value_portfolio(&as_of, &currency, &inputs)?;
    let cap_evaluation = apply_cap_policy(&mut valued_portfolio, options.risk_band)?;
    let content_sha256 = compute_book_digest(
        &as_of,
        &currency,
        &valued_portfolio,
        cap_evaluation.risk_band,
        None,
        None,
    );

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

pub(crate) fn csv_cell<'a>(
    col_map: &BTreeMap<&str, usize>,
    row: &'a [String],
    name: &str,
) -> Option<&'a str> {
    col_map.get(name).map(|&idx| row[idx].as_str())
}

/// Parses and validates a local portfolio CSV payload (pure-Rust RFC 4180).
///
/// Required columns: `symbol`, `asset_class`, `currency`, `as_of`, plus either
/// `market_value` or (`quantity`/`shares` and `last_price`).
/// Optional columns: `name`, `quantity`/`shares`, `last_price`, `cost_basis`, `change_bps`.
pub fn parse_portfolio_csv(
    csv_text: &str,
    options: &PortfolioIngestOptions,
) -> Result<ValidatedPortfolioBook, IngestError> {
    parse_portfolio_csv_internal(csv_text, options, None, None)
}

/// Parses and validates a local portfolio CSV payload with explicit FX rate
/// normalization for mixed ISO 4217 currencies (PRD-09 D004).
///
/// When `base_currency` is `Some`, all holdings whose currency differs from
/// `base_currency` are normalized deterministically into `base_currency` via
/// `fx_provider`. When `base_currency` is `None`, the first row's currency
/// serves as the portfolio base currency.
pub fn parse_portfolio_csv_with_fx(
    csv_text: &str,
    options: &PortfolioIngestOptions,
    base_currency: Option<&str>,
    fx_provider: &dyn FxRateProvider,
) -> Result<ValidatedPortfolioBook, IngestError> {
    let validated_base = match base_currency {
        Some(raw) => Some(validate_currency(raw, None, "currency").map_err(|issue| {
            IngestError::ValidationFailed {
                issues: vec![issue],
            }
        })?),
        None => None,
    };
    parse_portfolio_csv_internal(csv_text, options, validated_base, Some(fx_provider))
}

fn parse_portfolio_csv_internal(
    csv_text: &str,
    options: &PortfolioIngestOptions,
    expected_currency: Option<String>,
    fx_provider: Option<&dyn FxRateProvider>,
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
        "cost_basis",
        "sector",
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

    let mut parse_issues = Vec::new();
    let mut normalized_rows = Vec::with_capacity(rows.len());

    for (idx, row) in rows.iter().enumerate() {
        let row_num = idx + 2; // 1-based line number including header
        let asset_class = match parse_asset_class(
            csv_cell(&col_map, row, "asset_class").expect("verified required column"),
            Some(row_num),
            "asset_class",
        ) {
            Ok(ac) => ac,
            Err(issue) => {
                parse_issues.push(issue);
                continue;
            }
        };

        let symbol = csv_cell(&col_map, row, "symbol")
            .expect("verified required column")
            .to_string();
        let name = csv_cell(&col_map, row, "name").unwrap_or("").to_string();
        let currency = csv_cell(&col_map, row, "currency")
            .expect("verified required column")
            .to_string();
        let as_of = csv_cell(&col_map, row, "as_of")
            .expect("verified required column")
            .to_string();

        let qty_raw =
            csv_cell(&col_map, row, "quantity").or_else(|| csv_cell(&col_map, row, "shares"));
        let shares = match qty_raw.map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw) => match parse_non_negative_f64_str(raw, Some(row_num), "quantity") {
                Ok(v) => Some(v),
                Err(issue) => {
                    parse_issues.push(issue);
                    None
                }
            },
            None => None,
        };

        let market_value = match csv_cell(&col_map, row, "market_value")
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

        let last_price = match csv_cell(&col_map, row, "last_price")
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

        let cost_basis = match csv_cell(&col_map, row, "cost_basis")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => match parse_non_negative_f64_str(raw, Some(row_num), "cost_basis") {
                Ok(v) => Some(v),
                Err(issue) => {
                    parse_issues.push(issue);
                    None
                }
            },
            None => None,
        };

        let change_bps = match parse_optional_change_bps_str(
            csv_cell(&col_map, row, "change_bps"),
            Some(row_num),
            "change_bps",
        ) {
            Ok(v) => v,
            Err(issue) => {
                parse_issues.push(issue);
                None
            }
        };

        let sector = csv_cell(&col_map, row, "sector")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        normalized_rows.push(NormalizedHoldingRow {
            symbol,
            name,
            asset_class,
            shares,
            market_value,
            last_price,
            cost_basis,
            sector,
            change_bps,
            currency: Some(currency),
            as_of: Some(as_of),
            row_index: row_num,
        });
    }

    if !parse_issues.is_empty() {
        return Err(IngestError::ValidationFailed {
            issues: parse_issues,
        });
    }

    finalize_portfolio_book(
        normalized_rows,
        options,
        expected_currency,
        None,
        fx_provider,
    )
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
    cost_basis: Option<f64>,
    #[serde(default)]
    sector: Option<String>,
    #[serde(default)]
    change_bps: Option<i64>,
    #[serde(default)]
    currency: Option<String>,
    #[serde(default)]
    as_of: Option<String>,
}

/// Parses and validates a local portfolio JSON payload with strict closed-schema
/// and duplicate-key checking.
pub fn parse_portfolio_json(
    json_text: &str,
    options: &PortfolioIngestOptions,
) -> Result<ValidatedPortfolioBook, IngestError> {
    parse_portfolio_json_internal(json_text, options, None, None)
}

/// Parses and validates a local portfolio JSON payload with explicit FX rate
/// normalization for mixed ISO 4217 holding currencies (PRD-09 D004).
pub fn parse_portfolio_json_with_fx(
    json_text: &str,
    options: &PortfolioIngestOptions,
    fx_provider: &dyn FxRateProvider,
) -> Result<ValidatedPortfolioBook, IngestError> {
    parse_portfolio_json_internal(json_text, options, None, Some(fx_provider))
}

fn parse_portfolio_json_internal(
    json_text: &str,
    options: &PortfolioIngestOptions,
    base_currency_override: Option<String>,
    fx_provider: Option<&dyn FxRateProvider>,
) -> Result<ValidatedPortfolioBook, IngestError> {
    if json_text.len() > options.max_bytes {
        return Err(IngestError::PayloadTooLarge {
            max_bytes: options.max_bytes,
            actual_bytes: json_text.len(),
        });
    }

    reject_duplicate_json_keys(json_text)?;

    let raw: RawPortfolioJson =
        serde_json::from_str(json_text).map_err(|error| IngestError::MalformedJson {
            message: error.to_string(),
        })?;

    let mut issues = Vec::new();

    // Always validate top-level `currency` and `as_of` even if every holding
    // specifies its own overrides or a caller supplies a base currency override.
    let top_currency = match validate_currency(&raw.currency, None, "currency") {
        Ok(c) => Some(c),
        Err(issue) => {
            issues.push(issue);
            None
        }
    };
    let top_as_of = match validate_as_of(&raw.as_of, options.reference_now, None, "as_of") {
        Ok(d) => Some(d),
        Err(issue) => {
            issues.push(issue);
            None
        }
    };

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

        // When a base_currency_override is applied to a JSON book, holdings that
        // omitted per-holding `currency` inherit the JSON file's top-level currency
        // as their original source currency prior to FX normalization.
        let effective_holding_currency = if base_currency_override.is_some() {
            item.currency.or_else(|| top_currency.clone())
        } else {
            item.currency
        };

        normalized_rows.push(NormalizedHoldingRow {
            symbol: item.symbol,
            name: item.name.unwrap_or_default(),
            asset_class,
            shares: item.quantity.or(item.shares),
            market_value: item.market_value,
            last_price: item.last_price,
            cost_basis: item.cost_basis,
            sector: item.sector,
            change_bps: item.change_bps,
            currency: effective_holding_currency,
            as_of: item.as_of,
            row_index: row_num,
        });
    }

    if !issues.is_empty() {
        return Err(IngestError::ValidationFailed { issues });
    }

    let expected_currency = base_currency_override.or(top_currency);
    let mut book = finalize_portfolio_book(
        normalized_rows,
        options,
        expected_currency,
        top_as_of,
        fx_provider,
    )?;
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

/// Reads and validates a portfolio CSV or JSON file from disk with explicit FX
/// normalization for mixed ISO 4217 holding currencies.
///
/// Validates `base_currency` upfront for both CSV and JSON files; when `Some`,
/// all holdings are normalized into that validated base currency.
pub fn ingest_portfolio_file_with_fx(
    path: &Path,
    options: &PortfolioIngestOptions,
    base_currency: Option<&str>,
    fx_provider: &dyn FxRateProvider,
) -> Result<ValidatedPortfolioBook, IngestError> {
    let validated_base = match base_currency {
        Some(raw) => Some(validate_currency(raw, None, "currency").map_err(|issue| {
            IngestError::ValidationFailed {
                issues: vec![issue],
            }
        })?),
        None => None,
    };
    let format = PortfolioIngestFormat::from_path(path)?;
    let text = read_bounded_utf8_file(path, options.allowed_root.as_deref(), options.max_bytes)?;
    match format {
        PortfolioIngestFormat::Csv => {
            parse_portfolio_csv_internal(&text, options, validated_base, Some(fx_provider))
        }
        PortfolioIngestFormat::Json => {
            parse_portfolio_json_internal(&text, options, validated_base, Some(fx_provider))
        }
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
    reject_duplicate_json_keys(json_text)?;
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

fn asset_class_tag(asset_class: AssetClass) -> &'static str {
    match asset_class {
        AssetClass::SingleNameEquity => "single_name_equity",
        AssetClass::BroadMarketEtf => "broad_market_etf",
        AssetClass::FixedIncomeEtf => "fixed_income_etf",
        AssetClass::Cash => "cash",
    }
}

fn normalize_zero(value: f64) -> f64 {
    if value == 0.0 { 0.0 } else { value }
}

pub(crate) fn update_len_prefixed(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

fn update_opt_i64(hasher: &mut Sha256, value: Option<i64>) {
    match value {
        None => hasher.update([0u8]),
        Some(v) => {
            hasher.update([1u8]);
            hasher.update(v.to_le_bytes());
        }
    }
}

fn update_opt_f64(hasher: &mut Sha256, value: Option<f64>) {
    match value {
        None => hasher.update([0u8]),
        Some(v) => {
            hasher.update([1u8]);
            hasher.update(normalize_zero(v).to_bits().to_le_bytes());
        }
    }
}

fn update_opt_str(hasher: &mut Sha256, value: Option<&str>) {
    match value {
        None => hasher.update([0u8]),
        Some(s) => {
            hasher.update([1u8]);
            update_len_prefixed(hasher, s.as_bytes());
        }
    }
}

fn compute_book_digest(
    as_of: &str,
    currency: &str,
    valued: &ValuedPortfolio,
    risk_band: RiskBand,
    target_mix: Option<&ValidatedTargetMix>,
    watchlist: Option<&ValidatedWatchlist>,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"terminalq-live-book-v3\n");
    update_len_prefixed(&mut hasher, as_of.as_bytes());
    update_len_prefixed(&mut hasher, currency.as_bytes());
    update_len_prefixed(&mut hasher, risk_band.value().as_bytes());

    let mut sorted_holdings: Vec<_> = valued.holdings.iter().collect();
    sorted_holdings.sort_by(|a, b| a.symbol.cmp(&b.symbol));
    hasher.update((sorted_holdings.len() as u64).to_le_bytes());
    for h in sorted_holdings {
        update_len_prefixed(&mut hasher, h.symbol.as_bytes());
        update_len_prefixed(&mut hasher, h.name.as_bytes());
        update_len_prefixed(&mut hasher, asset_class_tag(h.asset_class).as_bytes());
        hasher.update([u8::from(h.cap_eligible)]);
        update_opt_f64(&mut hasher, h.shares);
        hasher.update(h.market_value_cents.to_le_bytes());
        update_opt_i64(&mut hasher, h.cost_basis_cents);
        update_opt_str(&mut hasher, h.sector.as_deref());
        update_opt_i64(&mut hasher, h.last_price_cents);
        update_opt_i64(&mut hasher, h.change_bps);
        update_opt_str(&mut hasher, h.source_currency.as_deref());
        update_opt_f64(&mut hasher, h.source_market_value);
        update_opt_f64(&mut hasher, h.fx_rate_applied);
        update_opt_str(&mut hasher, h.fx_as_of.as_deref());
    }

    match target_mix {
        None => hasher.update([0u8]),
        Some(tm) => {
            hasher.update([1u8]);
            hasher.update(normalize_zero(tm.equity_pct()).to_bits().to_le_bytes());
            hasher.update(
                normalize_zero(tm.fixed_income_pct())
                    .to_bits()
                    .to_le_bytes(),
            );
            hasher.update(normalize_zero(tm.cash_pct()).to_bits().to_le_bytes());
        }
    }

    match watchlist {
        None => hasher.update([0u8]),
        Some(wl) => {
            hasher.update([1u8]);
            let recomputed = wl.recompute_content_sha256();
            update_len_prefixed(&mut hasher, recomputed.as_bytes());
        }
    }

    hex_lower(&hasher.finalize())
}

/// Computes the legacy `v2` canonical book digest (`terminalq-live-book-v2`)
/// to preserve backwards-compatible idempotency replay for historical pre-T908
/// persisted imports.
pub fn compute_book_digest_v2(
    as_of: &str,
    currency: &str,
    valued: &ValuedPortfolio,
    risk_band: RiskBand,
    target_mix: Option<&ValidatedTargetMix>,
    watchlist: Option<&ValidatedWatchlist>,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"terminalq-live-book-v2\n");
    update_len_prefixed(&mut hasher, as_of.as_bytes());
    update_len_prefixed(&mut hasher, currency.as_bytes());
    update_len_prefixed(&mut hasher, risk_band.value().as_bytes());

    let mut sorted_holdings: Vec<_> = valued.holdings.iter().collect();
    sorted_holdings.sort_by(|a, b| a.symbol.cmp(&b.symbol));
    hasher.update((sorted_holdings.len() as u64).to_le_bytes());
    for h in sorted_holdings {
        update_len_prefixed(&mut hasher, h.symbol.as_bytes());
        update_len_prefixed(&mut hasher, h.name.as_bytes());
        update_len_prefixed(&mut hasher, asset_class_tag(h.asset_class).as_bytes());
        hasher.update([u8::from(h.cap_eligible)]);
        hasher.update(h.market_value_cents.to_le_bytes());
        update_opt_i64(&mut hasher, h.last_price_cents);
        update_opt_i64(&mut hasher, h.change_bps);
    }

    match target_mix {
        None => hasher.update([0u8]),
        Some(tm) => {
            hasher.update([1u8]);
            hasher.update(normalize_zero(tm.equity_pct()).to_bits().to_le_bytes());
            hasher.update(
                normalize_zero(tm.fixed_income_pct())
                    .to_bits()
                    .to_le_bytes(),
            );
            hasher.update(normalize_zero(tm.cash_pct()).to_bits().to_le_bytes());
        }
    }

    match watchlist {
        None => hasher.update([0u8]),
        Some(wl) => {
            hasher.update([1u8]);
            let recomputed = wl.recompute_content_sha256();
            update_len_prefixed(&mut hasher, recomputed.as_bytes());
        }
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
