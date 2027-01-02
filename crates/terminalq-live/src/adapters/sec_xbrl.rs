//! Pure-Rust SEC EDGAR XBRL `companyfacts` JSON normalizer (PRD-12 R003).
//!
//! Normalizes `data.sec.gov/api/xbrl/companyfacts/CIK{cik}.json` payloads into
//! canonical annual, quarterly, and trailing-twelve-month (TTM) financial
//! statements with exact accession number, taxonomy tag, unit, fiscal period,
//! filing date, and restatement provenance.
//!
//! Guarantees:
//! - Strictly bounded UTF-8 byte ceiling (default 32 MiB) failing closed on
//!   oversize, malformed, or non-finite inputs.
//! - Zero-fill prohibition: missing or incompatible concepts emit
//!   [`XbrlMetricValue::Unavailable`] rather than `0.0` or synthetic estimates.
//! - Strict unit/currency compatibility: never mixes `USD`, `EUR`, `USD/shares`,
//!   or `shares` in derived formulas (gross profit, FCF, net debt, margins, TTM,
//!   YoY growth).
//! - Deterministic restatement precedence: latest `filed` date wins, then
//!   amended form (`10-K/A`, `10-Q/A`) over base form, then canonical concept
//!   priority, then lexicographically largest accession number.
//! - Fiscal-year-end shift safety: slots key on `(period_end, duration_bucket)`
//!   rather than raw `fy` integer alone; stub periods are excluded from full
//!   annual/quarterly slots.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{Datelike, NaiveDate};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use crate::adapters::sec_edgar::{validate_accession_number, validate_cik};

/// Default maximum UTF-8 size accepted for one `companyfacts` JSON payload (32 MiB).
pub const DEFAULT_MAX_COMPANYFACTS_BYTES: usize = 32 * 1024 * 1024;

/// Maximum number of annual periods emitted in normalized output (newest first).
pub const MAX_NORMALIZED_ANNUAL_PERIODS: usize = 20;

/// Maximum number of quarterly periods emitted in normalized output (newest first).
pub const MAX_NORMALIZED_QUARTERLY_PERIODS: usize = 40;

/// Errors emitted while normalizing SEC EDGAR XBRL `companyfacts` JSON.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum SecXbrlError {
    #[error("companyfacts payload ({byte_len} bytes) exceeds cap ({max_bytes} bytes)")]
    PayloadTooLarge { byte_len: usize, max_bytes: usize },

    #[error("malformed companyfacts JSON: {reason}")]
    MalformedJson { reason: &'static str },

    #[error("invalid companyfacts CIK: {reason}")]
    InvalidCik { reason: &'static str },

    #[error("companyfacts payload missing required object `{field}`")]
    MissingField { field: &'static str },
}

/// Classification of a normalized reporting period.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum XbrlPeriodKind {
    Annual,
    Quarterly,
    Ttm,
}

/// Whether a metric value was reported directly in XBRL or derived from reported facts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum XbrlDerivation {
    Reported,
    Derived,
}

/// Full primary-source provenance attached to every reported or derived metric.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct XbrlFactCitation {
    pub accession_number: String,
    pub taxonomy: String,
    pub tag: String,
    pub unit: String,
    pub form: String,
    pub fiscal_year: Option<i32>,
    pub fiscal_period: Option<String>,
    pub period_start: Option<String>,
    pub period_end: String,
    pub filed: String,
    pub restated: bool,
    pub superseded_accessions: Vec<String>,
}

/// Explicit tri-state metric representation preventing silent zero-filling.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum XbrlMetricValue {
    Available {
        value: f64,
        unit: String,
        derivation: XbrlDerivation,
        citations: Vec<XbrlFactCitation>,
    },
    Unavailable {
        reason: String,
    },
}

impl XbrlMetricValue {
    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self::Unavailable {
            reason: reason.into(),
        }
    }

    pub fn value(&self) -> Option<f64> {
        match self {
            Self::Available { value, .. } => Some(*value),
            Self::Unavailable { .. } => None,
        }
    }

    pub fn unit(&self) -> Option<&str> {
        match self {
            Self::Available { unit, .. } => Some(unit.as_str()),
            Self::Unavailable { .. } => None,
        }
    }

    pub fn citations(&self) -> &[XbrlFactCitation] {
        match self {
            Self::Available { citations, .. } => citations.as_slice(),
            Self::Unavailable { .. } => &[],
        }
    }

    pub fn is_available(&self) -> bool {
        matches!(self, Self::Available { .. })
    }
}

/// Canonical normalized Income Statement values for one period.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IncomeStatement {
    pub revenue: XbrlMetricValue,
    pub cost_of_revenue: XbrlMetricValue,
    pub gross_profit: XbrlMetricValue,
    pub operating_income: XbrlMetricValue,
    pub net_income: XbrlMetricValue,
    pub eps_basic: XbrlMetricValue,
    pub eps_diluted: XbrlMetricValue,
}

/// Canonical normalized Balance Sheet values as of period end.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BalanceSheet {
    pub cash_and_equivalents: XbrlMetricValue,
    pub short_term_investments: XbrlMetricValue,
    pub total_cash_and_short_term_investments: XbrlMetricValue,
    pub total_debt: XbrlMetricValue,
    pub net_debt: XbrlMetricValue,
    pub total_assets: XbrlMetricValue,
    pub total_liabilities: XbrlMetricValue,
    pub stockholders_equity: XbrlMetricValue,
    pub diluted_shares: XbrlMetricValue,
    pub common_shares_outstanding: XbrlMetricValue,
}

/// Canonical normalized Cash Flow Statement values for one period.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CashFlowStatement {
    pub operating_cash_flow: XbrlMetricValue,
    pub capital_expenditures: XbrlMetricValue,
    pub free_cash_flow: XbrlMetricValue,
}

/// Derived percentage margins and year-over-year growth series.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DerivedMarginsAndGrowth {
    pub gross_margin_pct: XbrlMetricValue,
    pub operating_margin_pct: XbrlMetricValue,
    pub net_margin_pct: XbrlMetricValue,
    pub fcf_margin_pct: XbrlMetricValue,
    pub revenue_yoy_pct: XbrlMetricValue,
    pub operating_income_yoy_pct: XbrlMetricValue,
    pub net_income_yoy_pct: XbrlMetricValue,
    pub fcf_yoy_pct: XbrlMetricValue,
}

/// One normalized annual, quarterly, or TTM financial period.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NormalizedFinancialPeriod {
    pub period_kind: XbrlPeriodKind,
    pub period_start: Option<String>,
    pub period_end: String,
    pub fiscal_year: Option<i32>,
    pub fiscal_period: Option<String>,
    pub currency: Option<String>,
    pub income_statement: IncomeStatement,
    pub balance_sheet: BalanceSheet,
    pub cash_flow: CashFlowStatement,
    pub derived: DerivedMarginsAndGrowth,
}

/// Normalized SEC EDGAR XBRL `companyfacts` output for one issuer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NormalizedCompanyFacts {
    pub cik: String,
    pub entity_name: String,
    pub annual: Vec<NormalizedFinancialPeriod>,
    pub quarterly: Vec<NormalizedFinancialPeriod>,
    pub ttm: Option<NormalizedFinancialPeriod>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum ConceptId {
    Revenue,
    CostOfRevenue,
    GrossProfit,
    OperatingIncome,
    NetIncome,
    EpsBasic,
    EpsDiluted,
    CashAndEquivalents,
    ShortTermInvestments,
    LongTermDebt,
    LongTermDebtCurrent,
    ShortTermBorrowings,
    TotalDebtCombined,
    TotalAssets,
    TotalLiabilities,
    StockholdersEquity,
    DilutedShares,
    CommonSharesOutstanding,
    OperatingCashFlow,
    CapitalExpenditures,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExpectedUnit {
    Monetary,
    PerShare,
    Shares,
}

impl ConceptId {
    fn expected_unit(self) -> ExpectedUnit {
        match self {
            Self::EpsBasic | Self::EpsDiluted => ExpectedUnit::PerShare,
            Self::DilutedShares | Self::CommonSharesOutstanding => ExpectedUnit::Shares,
            _ => ExpectedUnit::Monetary,
        }
    }

    fn is_instant(self) -> bool {
        matches!(
            self,
            Self::CashAndEquivalents
                | Self::ShortTermInvestments
                | Self::LongTermDebt
                | Self::LongTermDebtCurrent
                | Self::ShortTermBorrowings
                | Self::TotalDebtCombined
                | Self::TotalAssets
                | Self::TotalLiabilities
                | Self::StockholdersEquity
                | Self::CommonSharesOutstanding
        )
    }

    fn candidates(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Self::Revenue => &[
                (
                    "us-gaap",
                    "RevenueFromContractWithCustomerExcludingAssessedTax",
                ),
                ("us-gaap", "Revenues"),
                ("us-gaap", "SalesRevenueNet"),
                ("us-gaap", "SalesRevenueGoodsNet"),
                (
                    "us-gaap",
                    "RevenueFromContractWithCustomerIncludingAssessedTax",
                ),
                ("ifrs-full", "Revenue"),
            ],
            Self::CostOfRevenue => &[
                ("us-gaap", "CostOfGoodsAndServicesSold"),
                ("us-gaap", "CostOfRevenue"),
                ("us-gaap", "CostOfGoodsSold"),
                ("ifrs-full", "CostOfSales"),
            ],
            Self::GrossProfit => &[("us-gaap", "GrossProfit"), ("ifrs-full", "GrossProfit")],
            Self::OperatingIncome => &[
                ("us-gaap", "OperatingIncomeLoss"),
                ("ifrs-full", "ProfitLossFromOperatingActivities"),
            ],
            Self::NetIncome => &[
                ("us-gaap", "NetIncomeLoss"),
                ("us-gaap", "ProfitLoss"),
                ("ifrs-full", "ProfitLossAttributableToOwnersOfParent"),
            ],
            Self::EpsBasic => &[
                ("us-gaap", "EarningsPerShareBasic"),
                ("ifrs-full", "BasicEarningsLossPerShare"),
            ],
            Self::EpsDiluted => &[
                ("us-gaap", "EarningsPerShareDiluted"),
                ("ifrs-full", "DilutedEarningsLossPerShare"),
            ],
            Self::CashAndEquivalents => &[
                ("us-gaap", "CashAndCashEquivalentsAtCarryingValue"),
                (
                    "us-gaap",
                    "CashCashEquivalentsRestrictedCashAndRestrictedCashEquivalents",
                ),
                ("ifrs-full", "CashAndCashEquivalents"),
            ],
            Self::ShortTermInvestments => &[
                ("us-gaap", "MarketableSecuritiesCurrent"),
                ("us-gaap", "ShortTermInvestments"),
                ("us-gaap", "AvailableForSaleSecuritiesDebtSecuritiesCurrent"),
            ],
            Self::LongTermDebt => &[
                ("us-gaap", "LongTermDebtNoncurrent"),
                ("us-gaap", "LongTermDebt"),
                ("us-gaap", "LongTermNotesPayable"),
                ("ifrs-full", "NoncurrentBorrowings"),
            ],
            Self::LongTermDebtCurrent => &[
                ("us-gaap", "LongTermDebtCurrent"),
                ("us-gaap", "LongTermDebtAndCapitalLeaseObligationsCurrent"),
                ("ifrs-full", "CurrentPortionOfLongtermBorrowings"),
            ],
            Self::ShortTermBorrowings => &[
                ("us-gaap", "ShortTermBorrowings"),
                ("us-gaap", "CommercialPaper"),
                ("ifrs-full", "CurrentBorrowings"),
            ],
            Self::TotalDebtCombined => &[
                ("us-gaap", "DebtAndCapitalLeaseObligations"),
                ("us-gaap", "DebtLongtermAndShorttermCombinedAmount"),
            ],
            Self::TotalAssets => &[("us-gaap", "Assets"), ("ifrs-full", "Assets")],
            Self::TotalLiabilities => &[("us-gaap", "Liabilities"), ("ifrs-full", "Liabilities")],
            Self::StockholdersEquity => &[
                ("us-gaap", "StockholdersEquity"),
                (
                    "us-gaap",
                    "StockholdersEquityIncludingPortionAttributableToNoncontrollingInterest",
                ),
                ("ifrs-full", "Equity"),
            ],
            Self::DilutedShares => &[
                ("us-gaap", "WeightedAverageNumberOfDilutedSharesOutstanding"),
                (
                    "ifrs-full",
                    "DilutedWeightedAverageNumberOfSharesOutstanding",
                ),
            ],
            Self::CommonSharesOutstanding => &[
                ("dei", "EntityCommonStockSharesOutstanding"),
                ("us-gaap", "CommonStockSharesOutstanding"),
            ],
            Self::OperatingCashFlow => &[
                ("us-gaap", "NetCashProvidedByUsedInOperatingActivities"),
                (
                    "us-gaap",
                    "NetCashProvidedByUsedInOperatingActivitiesContinuingOperations",
                ),
                ("ifrs-full", "CashFlowsFromUsedInOperatingActivities"),
            ],
            Self::CapitalExpenditures => &[
                ("us-gaap", "PaymentsToAcquirePropertyPlantAndEquipment"),
                ("us-gaap", "PaymentsToAcquireProductiveAssets"),
                (
                    "ifrs-full",
                    "PurchaseOfPropertyPlantAndEquipmentClassifiedAsInvestingActivities",
                ),
            ],
        }
    }

    const ALL: [ConceptId; 20] = [
        Self::Revenue,
        Self::CostOfRevenue,
        Self::GrossProfit,
        Self::OperatingIncome,
        Self::NetIncome,
        Self::EpsBasic,
        Self::EpsDiluted,
        Self::CashAndEquivalents,
        Self::ShortTermInvestments,
        Self::LongTermDebt,
        Self::LongTermDebtCurrent,
        Self::ShortTermBorrowings,
        Self::TotalDebtCombined,
        Self::TotalAssets,
        Self::TotalLiabilities,
        Self::StockholdersEquity,
        Self::DilutedShares,
        Self::CommonSharesOutstanding,
        Self::OperatingCashFlow,
        Self::CapitalExpenditures,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum DurationBucket {
    Annual,
    Quarterly,
    Ytd,
    Instant,
}

#[derive(Debug, Clone)]
struct CandidateFact {
    taxonomy: String,
    tag: String,
    tag_priority: usize,
    unit: String,
    currency: Option<String>,
    value: f64,
    accession_number: String,
    form: String,
    is_amended_form: bool,
    fiscal_year: Option<i32>,
    fiscal_period: Option<String>,
    period_start: Option<NaiveDate>,
    period_end: NaiveDate,
    duration_days: Option<i64>,
    filed: NaiveDate,
}

#[derive(Debug, Clone)]
struct SelectedFact {
    fact: CandidateFact,
    earliest_filed: NaiveDate,
    original_fiscal_year: Option<i32>,
    original_fiscal_period: Option<String>,
    restated: bool,
    superseded_accessions: Vec<String>,
}

impl SelectedFact {
    fn to_citation(&self) -> XbrlFactCitation {
        XbrlFactCitation {
            accession_number: self.fact.accession_number.clone(),
            taxonomy: self.fact.taxonomy.clone(),
            tag: self.fact.tag.clone(),
            unit: self.fact.unit.clone(),
            form: self.fact.form.clone(),
            fiscal_year: self.fact.fiscal_year,
            fiscal_period: self.fact.fiscal_period.clone(),
            period_start: self
                .fact
                .period_start
                .map(|d| d.format("%Y-%m-%d").to_string()),
            period_end: self.fact.period_end.format("%Y-%m-%d").to_string(),
            filed: self.fact.filed.format("%Y-%m-%d").to_string(),
            restated: self.restated,
            superseded_accessions: self.superseded_accessions.clone(),
        }
    }

    fn to_metric(&self) -> XbrlMetricValue {
        XbrlMetricValue::Available {
            value: self.fact.value,
            unit: self.fact.unit.clone(),
            derivation: XbrlDerivation::Reported,
            citations: vec![self.to_citation()],
        }
    }
}

/// Normalizes an SEC EDGAR `companyfacts` JSON payload using [`DEFAULT_MAX_COMPANYFACTS_BYTES`].
pub fn normalize_companyfacts_json(raw_json: &str) -> Result<NormalizedCompanyFacts, SecXbrlError> {
    normalize_companyfacts_json_bounded(raw_json, DEFAULT_MAX_COMPANYFACTS_BYTES)
}

/// Normalizes an SEC EDGAR `companyfacts` JSON payload under an explicit UTF-8 byte cap.
pub fn normalize_companyfacts_json_bounded(
    raw_json: &str,
    max_bytes: usize,
) -> Result<NormalizedCompanyFacts, SecXbrlError> {
    if raw_json.len() > max_bytes {
        return Err(SecXbrlError::PayloadTooLarge {
            byte_len: raw_json.len(),
            max_bytes,
        });
    }
    let root: Value = serde_json::from_str(raw_json).map_err(|_| SecXbrlError::MalformedJson {
        reason: "invalid JSON syntax",
    })?;
    let obj = root.as_object().ok_or(SecXbrlError::MalformedJson {
        reason: "root value must be a JSON object",
    })?;

    let cik_raw = match obj.get("cik") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n
            .as_u64()
            .ok_or(SecXbrlError::InvalidCik {
                reason: "numeric CIK must be an unsigned integer",
            })?
            .to_string(),
        None => return Err(SecXbrlError::MissingField { field: "cik" }),
        _ => {
            return Err(SecXbrlError::InvalidCik {
                reason: "CIK must be a string or unsigned integer",
            });
        }
    };
    let padded_cik = format!("{:0>10}", cik_raw.trim());
    let cik = validate_cik(&padded_cik).map_err(|_| SecXbrlError::InvalidCik {
        reason: "CIK must be 1..=10 ASCII digits",
    })?;

    let entity_name = obj
        .get("entityName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(200).collect::<String>())
        .unwrap_or_else(|| format!("CIK {cik}"));

    let facts_obj = obj
        .get("facts")
        .and_then(Value::as_object)
        .ok_or(SecXbrlError::MissingField { field: "facts" })?;

    let mut grouped: BTreeMap<(NaiveDate, DurationBucket, ConceptId, String), Vec<CandidateFact>> =
        BTreeMap::new();

    for concept in ConceptId::ALL {
        for (priority, &(taxonomy, tag)) in concept.candidates().iter().enumerate() {
            let Some(tax_obj) = facts_obj.get(taxonomy).and_then(Value::as_object) else {
                continue;
            };
            let Some(tag_obj) = tax_obj.get(tag).and_then(Value::as_object) else {
                continue;
            };
            let Some(units_obj) = tag_obj.get("units").and_then(Value::as_object) else {
                continue;
            };
            for (unit_key, entries_val) in units_obj {
                let Some(parsed_unit) = classify_unit(unit_key, concept.expected_unit()) else {
                    continue;
                };
                let Some(entries) = entries_val.as_array() else {
                    continue;
                };
                for entry in entries {
                    let Some(fact) = parse_fact_entry(
                        concept,
                        taxonomy,
                        tag,
                        priority,
                        unit_key,
                        &parsed_unit,
                        entry,
                    ) else {
                        continue;
                    };
                    let bucket = classify_duration_bucket(concept, fact.duration_days);
                    let Some(bucket) = bucket else {
                        continue;
                    };
                    let unit_group_key = parsed_unit
                        .currency
                        .clone()
                        .unwrap_or_else(|| "shares".to_string());
                    grouped
                        .entry((fact.period_end, bucket, concept, unit_group_key))
                        .or_default()
                        .push(fact);
                }
            }
        }
    }

    let mut selected_duration: BTreeMap<(NaiveDate, DurationBucket, ConceptId), SelectedFact> =
        BTreeMap::new();
    let mut selected_instant: BTreeMap<(NaiveDate, ConceptId), SelectedFact> = BTreeMap::new();
    let mut ytd_facts: BTreeMap<(ConceptId, NaiveDate, NaiveDate, String), SelectedFact> =
        BTreeMap::new();

    // Collapse each unit group first, then choose the dominant/latest group per
    // (period_end, bucket, concept) so mixed currencies never silently overwrite.
    let mut by_slot: BTreeMap<(NaiveDate, DurationBucket, ConceptId), Vec<SelectedFact>> =
        BTreeMap::new();
    for ((period_end, bucket, concept, unit_key), candidates) in grouped {
        let Some(winner) = select_winning_fact(candidates) else {
            continue;
        };
        if bucket == DurationBucket::Ytd {
            if let Some(start) = winner.fact.period_start {
                ytd_facts.insert((concept, start, period_end, unit_key), winner);
            }
            continue;
        }
        // Also retain 3-month standalone quarters in `ytd_facts` so TTM Path 2
        // supports `FY + Q1 - prior_Q1` when standalone Q4 is absent.
        if bucket == DurationBucket::Quarterly {
            if let Some(start) = winner.fact.period_start {
                ytd_facts.insert((concept, start, period_end, unit_key), winner.clone());
            }
        }
        by_slot
            .entry((period_end, bucket, concept))
            .or_default()
            .push(winner);
    }

    for ((period_end, bucket, concept), mut winners) in by_slot {
        winners.sort_by(|a, b| compare_facts(&a.fact, &b.fact));
        let Some(chosen) = winners.pop() else {
            continue;
        };
        if bucket == DurationBucket::Instant {
            selected_instant.insert((period_end, concept), chosen);
        } else {
            selected_duration.insert((period_end, bucket, concept), chosen);
        }
    }

    // Collect distinct annual and quarterly period end dates (newest first).
    let mut annual_ends: BTreeSet<NaiveDate> = BTreeSet::new();
    let mut quarterly_ends: BTreeSet<NaiveDate> = BTreeSet::new();
    for &(end, bucket, _) in selected_duration.keys() {
        match bucket {
            DurationBucket::Annual => {
                annual_ends.insert(end);
            }
            DurationBucket::Quarterly => {
                quarterly_ends.insert(end);
            }
            _ => {}
        }
    }

    let mut annual_periods: Vec<NormalizedFinancialPeriod> = annual_ends
        .into_iter()
        .rev()
        .take(MAX_NORMALIZED_ANNUAL_PERIODS)
        .map(|end| {
            build_period(
                XbrlPeriodKind::Annual,
                end,
                DurationBucket::Annual,
                &selected_duration,
                &selected_instant,
            )
        })
        .collect();

    let mut quarterly_periods: Vec<NormalizedFinancialPeriod> = quarterly_ends
        .into_iter()
        .rev()
        .take(MAX_NORMALIZED_QUARTERLY_PERIODS)
        .map(|end| {
            build_period(
                XbrlPeriodKind::Quarterly,
                end,
                DurationBucket::Quarterly,
                &selected_duration,
                &selected_instant,
            )
        })
        .collect();

    attach_yoy_growth(&mut annual_periods, 330..=400);
    attach_yoy_growth(&mut quarterly_periods, 330..=400);

    let ttm = compute_ttm(
        &annual_periods,
        &quarterly_periods,
        &ytd_facts,
        &selected_instant,
    );

    Ok(NormalizedCompanyFacts {
        cik,
        entity_name,
        annual: annual_periods,
        quarterly: quarterly_periods,
        ttm,
    })
}

struct ParsedUnit {
    currency: Option<String>,
}

fn classify_unit(unit_key: &str, expected: ExpectedUnit) -> Option<ParsedUnit> {
    let trimmed = unit_key.trim();
    match expected {
        ExpectedUnit::Monetary => {
            if is_iso_currency_code(trimmed) {
                Some(ParsedUnit {
                    currency: Some(trimmed.to_ascii_uppercase()),
                })
            } else {
                None
            }
        }
        ExpectedUnit::PerShare => {
            let (curr, denom) = trimmed.split_once('/')?;
            if is_iso_currency_code(curr) && denom.eq_ignore_ascii_case("shares") {
                Some(ParsedUnit {
                    currency: Some(curr.to_ascii_uppercase()),
                })
            } else {
                None
            }
        }
        ExpectedUnit::Shares => {
            if trimmed.eq_ignore_ascii_case("shares") {
                Some(ParsedUnit { currency: None })
            } else {
                None
            }
        }
    }
}

fn is_iso_currency_code(raw: &str) -> bool {
    raw.len() == 3 && raw.bytes().all(|b| b.is_ascii_alphabetic())
}

fn parse_fact_entry(
    concept: ConceptId,
    taxonomy: &str,
    tag: &str,
    tag_priority: usize,
    unit_key: &str,
    parsed_unit: &ParsedUnit,
    entry: &Value,
) -> Option<CandidateFact> {
    let obj = entry.as_object()?;
    let val = obj.get("val")?.as_f64()?;
    if !val.is_finite() {
        return None;
    }

    let accn_raw = obj.get("accn")?.as_str()?;
    let accession_number = validate_accession_number(accn_raw).ok()?;

    let form_raw = obj.get("form")?.as_str()?.trim();
    if form_raw.is_empty() || form_raw.len() > 24 {
        return None;
    }
    let form = form_raw.to_ascii_uppercase();
    // Accept core periodic/current filing forms (and amendments).
    if !matches!(
        form.as_str(),
        "10-K"
            | "10-K/A"
            | "10-Q"
            | "10-Q/A"
            | "20-F"
            | "20-F/A"
            | "40-F"
            | "40-F/A"
            | "8-K"
            | "8-K/A"
    ) {
        return None;
    }
    let is_amended_form = form.ends_with("/A");

    let period_end = parse_iso_date(obj.get("end")?.as_str()?)?;
    let filed = parse_iso_date(obj.get("filed")?.as_str()?)?;

    let period_start = match obj.get("start").and_then(Value::as_str) {
        Some(raw) => Some(parse_iso_date(raw)?),
        None => None,
    };

    let duration_days = if concept.is_instant() {
        None
    } else {
        let start = period_start?;
        let days = period_end.signed_duration_since(start).num_days();
        if days < 0 {
            return None;
        }
        Some(days)
    };

    let fiscal_year = obj
        .get("fy")
        .and_then(Value::as_i64)
        .and_then(|v| i32::try_from(v).ok());
    let fiscal_period = obj
        .get("fp")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_uppercase())
        .filter(|s| !s.is_empty() && s.len() <= 8);

    Some(CandidateFact {
        taxonomy: taxonomy.to_string(),
        tag: tag.to_string(),
        tag_priority,
        unit: unit_key.trim().to_string(),
        currency: parsed_unit.currency.clone(),
        value: val,
        accession_number,
        form,
        is_amended_form,
        fiscal_year,
        fiscal_period,
        period_start,
        period_end,
        duration_days,
        filed,
    })
}

fn parse_iso_date(raw: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(raw.trim(), "%Y-%m-%d").ok()
}

fn classify_duration_bucket(
    concept: ConceptId,
    duration_days: Option<i64>,
) -> Option<DurationBucket> {
    if concept.is_instant() {
        return Some(DurationBucket::Instant);
    }
    let days = duration_days?;
    if (330..=385).contains(&days) {
        Some(DurationBucket::Annual)
    } else if (75..=105).contains(&days) {
        Some(DurationBucket::Quarterly)
    } else if (165..=290).contains(&days) {
        Some(DurationBucket::Ytd)
    } else {
        // Reject stub/transition periods from polluting annual/quarterly slots.
        None
    }
}

fn compare_facts(a: &CandidateFact, b: &CandidateFact) -> std::cmp::Ordering {
    // Latest filed wins; then amended form; then higher concept priority (lower index);
    // then lexicographically largest accession number for total determinism.
    a.filed
        .cmp(&b.filed)
        .then_with(|| a.is_amended_form.cmp(&b.is_amended_form))
        .then_with(|| b.tag_priority.cmp(&a.tag_priority))
        .then_with(|| a.accession_number.cmp(&b.accession_number))
}

fn select_winning_fact(mut candidates: Vec<CandidateFact>) -> Option<SelectedFact> {
    if candidates.is_empty() {
        return None;
    }
    candidates.sort_by(compare_facts);
    let earliest = &candidates[0];
    let earliest_filed = earliest.filed;
    let original_fiscal_year = earliest.fiscal_year;
    let original_fiscal_period = earliest.fiscal_period.clone();
    let winner = candidates.pop()?;
    let mut superseded = BTreeSet::new();
    let tolerance = 1e-6_f64;
    for older in &candidates {
        if older.accession_number != winner.accession_number
            && (older.value - winner.value).abs() > tolerance
        {
            superseded.insert(older.accession_number.clone());
        }
    }
    let restated = !superseded.is_empty();
    Some(SelectedFact {
        fact: winner,
        earliest_filed,
        original_fiscal_year,
        original_fiscal_period,
        restated,
        superseded_accessions: superseded.into_iter().collect(),
    })
}

fn build_period(
    period_kind: XbrlPeriodKind,
    period_end: NaiveDate,
    bucket: DurationBucket,
    selected_duration: &BTreeMap<(NaiveDate, DurationBucket, ConceptId), SelectedFact>,
    selected_instant: &BTreeMap<(NaiveDate, ConceptId), SelectedFact>,
) -> NormalizedFinancialPeriod {
    let dur = |c: ConceptId| selected_duration.get(&(period_end, bucket, c));
    let inst = |c: ConceptId| selected_instant.get(&(period_end, c));

    let revenue_sel = dur(ConceptId::Revenue);
    let primary_sel = revenue_sel.or_else(|| dur(ConceptId::NetIncome));
    let currency = revenue_sel
        .and_then(|s| s.fact.currency.clone())
        .or_else(|| dur(ConceptId::NetIncome).and_then(|s| s.fact.currency.clone()))
        .or_else(|| inst(ConceptId::TotalAssets).and_then(|s| s.fact.currency.clone()));

    let period_start = primary_sel
        .or_else(|| dur(ConceptId::OperatingCashFlow))
        .and_then(|s| s.fact.period_start)
        .map(|d| d.format("%Y-%m-%d").to_string());

    // Derive period-level `fiscal_year` from the earliest/original filing covering
    // this exact period (never from a later comparative filing's `fy`). If the
    // earliest available filing arrived > 200 days after `period_end`, it is a
    // comparative-only appearance in a later year's filing, so fall back to the
    // period's own calendar year. Avoid labeling a standalone Q4 quarterly slot
    // with a 10-K filing's `"FY"` marker.
    let fiscal_year = primary_sel
        .and_then(|s| {
            let lag_days = s
                .earliest_filed
                .signed_duration_since(period_end)
                .num_days();
            if lag_days > 200 {
                None
            } else {
                s.original_fiscal_year
            }
        })
        .or(Some(period_end.year()));
    let fiscal_period = match bucket {
        DurationBucket::Annual => Some("FY".to_string()),
        DurationBucket::Quarterly => {
            match primary_sel.and_then(|s| s.original_fiscal_period.as_deref()) {
                Some("FY") => Some("Q4".to_string()),
                Some(fp) => Some(fp.to_string()),
                None => None,
            }
        }
        _ => primary_sel.and_then(|s| s.original_fiscal_period.clone()),
    };

    let metric_or_unavail = |sel: Option<&SelectedFact>, label: &str| match sel {
        Some(s) => s.to_metric(),
        None => XbrlMetricValue::unavailable(format!("{label} not reported in XBRL")),
    };

    let revenue = metric_or_unavail(revenue_sel, "revenue");
    let cost_of_revenue = metric_or_unavail(dur(ConceptId::CostOfRevenue), "cost_of_revenue");
    let gross_profit = match dur(ConceptId::GrossProfit) {
        Some(s) => s.to_metric(),
        None => derive_difference(&revenue, &cost_of_revenue, "gross_profit"),
    };
    let operating_income = metric_or_unavail(dur(ConceptId::OperatingIncome), "operating_income");
    let net_income = metric_or_unavail(dur(ConceptId::NetIncome), "net_income");
    let eps_basic = metric_or_unavail(dur(ConceptId::EpsBasic), "eps_basic");
    let eps_diluted = metric_or_unavail(dur(ConceptId::EpsDiluted), "eps_diluted");

    let cash_and_equivalents =
        metric_or_unavail(inst(ConceptId::CashAndEquivalents), "cash_and_equivalents");
    let short_term_investments = metric_or_unavail(
        inst(ConceptId::ShortTermInvestments),
        "short_term_investments",
    );
    let total_cash_and_short_term_investments =
        match (&cash_and_equivalents, &short_term_investments) {
            (XbrlMetricValue::Available { .. }, XbrlMetricValue::Available { .. }) => {
                derive_sum(&cash_and_equivalents, &short_term_investments)
            }
            (XbrlMetricValue::Available { .. }, XbrlMetricValue::Unavailable { .. }) => {
                cash_and_equivalents.clone()
            }
            (XbrlMetricValue::Unavailable { .. }, XbrlMetricValue::Available { .. }) => {
                short_term_investments.clone()
            }
            _ => {
                XbrlMetricValue::unavailable("cash and short-term investments not reported in XBRL")
            }
        };

    let total_debt = derive_total_debt(
        inst(ConceptId::TotalDebtCombined),
        inst(ConceptId::LongTermDebt),
        inst(ConceptId::LongTermDebtCurrent),
        inst(ConceptId::ShortTermBorrowings),
    );
    let net_debt = derive_difference(
        &total_debt,
        &total_cash_and_short_term_investments,
        "net_debt",
    );

    let total_assets = metric_or_unavail(inst(ConceptId::TotalAssets), "total_assets");
    let total_liabilities =
        metric_or_unavail(inst(ConceptId::TotalLiabilities), "total_liabilities");
    let stockholders_equity =
        metric_or_unavail(inst(ConceptId::StockholdersEquity), "stockholders_equity");
    let diluted_shares = metric_or_unavail(dur(ConceptId::DilutedShares), "diluted_shares");
    let common_shares_outstanding = metric_or_unavail(
        inst(ConceptId::CommonSharesOutstanding),
        "common_shares_outstanding",
    );

    let operating_cash_flow =
        metric_or_unavail(dur(ConceptId::OperatingCashFlow), "operating_cash_flow");
    let capital_expenditures =
        metric_or_unavail(dur(ConceptId::CapitalExpenditures), "capital_expenditures");
    let free_cash_flow = derive_fcf(&operating_cash_flow, &capital_expenditures);

    let gross_margin_pct = derive_ratio_pct(&gross_profit, &revenue, "gross_margin_pct");
    let operating_margin_pct =
        derive_ratio_pct(&operating_income, &revenue, "operating_margin_pct");
    let net_margin_pct = derive_ratio_pct(&net_income, &revenue, "net_margin_pct");
    let fcf_margin_pct = derive_ratio_pct(&free_cash_flow, &revenue, "fcf_margin_pct");

    NormalizedFinancialPeriod {
        period_kind,
        period_start,
        period_end: period_end.format("%Y-%m-%d").to_string(),
        fiscal_year,
        fiscal_period,
        currency,
        income_statement: IncomeStatement {
            revenue,
            cost_of_revenue,
            gross_profit,
            operating_income,
            net_income,
            eps_basic,
            eps_diluted,
        },
        balance_sheet: BalanceSheet {
            cash_and_equivalents,
            short_term_investments,
            total_cash_and_short_term_investments,
            total_debt,
            net_debt,
            total_assets,
            total_liabilities,
            stockholders_equity,
            diluted_shares,
            common_shares_outstanding,
        },
        cash_flow: CashFlowStatement {
            operating_cash_flow,
            capital_expenditures,
            free_cash_flow,
        },
        derived: DerivedMarginsAndGrowth {
            gross_margin_pct,
            operating_margin_pct,
            net_margin_pct,
            fcf_margin_pct,
            revenue_yoy_pct: XbrlMetricValue::unavailable("prior-year comparison period absent"),
            operating_income_yoy_pct: XbrlMetricValue::unavailable(
                "prior-year comparison period absent",
            ),
            net_income_yoy_pct: XbrlMetricValue::unavailable("prior-year comparison period absent"),
            fcf_yoy_pct: XbrlMetricValue::unavailable("prior-year comparison period absent"),
        },
    }
}

fn derive_sum(a: &XbrlMetricValue, b: &XbrlMetricValue) -> XbrlMetricValue {
    match (a, b) {
        (
            XbrlMetricValue::Available {
                value: va,
                unit: ua,
                citations: ca,
                ..
            },
            XbrlMetricValue::Available {
                value: vb,
                unit: ub,
                citations: cb,
                ..
            },
        ) => {
            if !ua.eq_ignore_ascii_case(ub) {
                return XbrlMetricValue::unavailable("incompatible units for derived sum");
            }
            let sum = va + vb;
            if !sum.is_finite() {
                return XbrlMetricValue::unavailable("non-finite derived sum");
            }
            let mut citations = ca.clone();
            citations.extend(cb.iter().cloned());
            XbrlMetricValue::Available {
                value: sum,
                unit: ua.clone(),
                derivation: XbrlDerivation::Derived,
                citations,
            }
        }
        _ => XbrlMetricValue::unavailable("required component unavailable"),
    }
}

fn derive_difference(a: &XbrlMetricValue, b: &XbrlMetricValue, label: &str) -> XbrlMetricValue {
    match (a, b) {
        (
            XbrlMetricValue::Available {
                value: va,
                unit: ua,
                citations: ca,
                ..
            },
            XbrlMetricValue::Available {
                value: vb,
                unit: ub,
                citations: cb,
                ..
            },
        ) => {
            if !ua.eq_ignore_ascii_case(ub) {
                return XbrlMetricValue::unavailable(format!(
                    "incompatible units for derived {label} ({ua} vs {ub})"
                ));
            }
            let diff = va - vb;
            if !diff.is_finite() {
                return XbrlMetricValue::unavailable(format!("non-finite derived {label}"));
            }
            let mut citations = ca.clone();
            citations.extend(cb.iter().cloned());
            XbrlMetricValue::Available {
                value: diff,
                unit: ua.clone(),
                derivation: XbrlDerivation::Derived,
                citations,
            }
        }
        _ => XbrlMetricValue::unavailable(format!("{label} components unavailable in XBRL")),
    }
}

fn derive_fcf(ocf: &XbrlMetricValue, capex: &XbrlMetricValue) -> XbrlMetricValue {
    match (ocf, capex) {
        (
            XbrlMetricValue::Available {
                value: v_ocf,
                unit: u_ocf,
                citations: c_ocf,
                ..
            },
            XbrlMetricValue::Available {
                value: v_capex,
                unit: u_capex,
                citations: c_capex,
                ..
            },
        ) => {
            if !u_ocf.eq_ignore_ascii_case(u_capex) {
                return XbrlMetricValue::unavailable(format!(
                    "incompatible units for derived free_cash_flow ({u_ocf} vs {u_capex})"
                ));
            }
            // SEC `PaymentsToAcquirePropertyPlantAndEquipment` is usually reported positive;
            // subtract magnitude so negative-sign filings are not double-added.
            let fcf = v_ocf - v_capex.abs();
            if !fcf.is_finite() {
                return XbrlMetricValue::unavailable("non-finite derived free_cash_flow");
            }
            let mut citations = c_ocf.clone();
            citations.extend(c_capex.iter().cloned());
            XbrlMetricValue::Available {
                value: fcf,
                unit: u_ocf.clone(),
                derivation: XbrlDerivation::Derived,
                citations,
            }
        }
        _ => XbrlMetricValue::unavailable("operating cash flow or capex unavailable in XBRL"),
    }
}

fn derive_total_debt(
    combined: Option<&SelectedFact>,
    long_term: Option<&SelectedFact>,
    lt_current: Option<&SelectedFact>,
    short_term: Option<&SelectedFact>,
) -> XbrlMetricValue {
    if let Some(c) = combined {
        return c.to_metric();
    }
    let parts: Vec<&SelectedFact> = [long_term, lt_current, short_term]
        .into_iter()
        .flatten()
        .collect();
    if parts.is_empty() {
        return XbrlMetricValue::unavailable("debt concepts not reported in XBRL");
    }
    let base_unit = &parts[0].fact.unit;
    if parts
        .iter()
        .any(|p| !p.fact.unit.eq_ignore_ascii_case(base_unit))
    {
        return XbrlMetricValue::unavailable("incompatible units across debt components");
    }
    let total: f64 = parts.iter().map(|p| p.fact.value).sum();
    if !total.is_finite() {
        return XbrlMetricValue::unavailable("non-finite derived total_debt");
    }
    let citations: Vec<XbrlFactCitation> = parts.iter().map(|p| p.to_citation()).collect();
    let derivation = if parts.len() == 1 {
        XbrlDerivation::Reported
    } else {
        XbrlDerivation::Derived
    };
    XbrlMetricValue::Available {
        value: total,
        unit: base_unit.clone(),
        derivation,
        citations,
    }
}

fn derive_ratio_pct(
    numerator: &XbrlMetricValue,
    denominator: &XbrlMetricValue,
    label: &str,
) -> XbrlMetricValue {
    match (numerator, denominator) {
        (
            XbrlMetricValue::Available {
                value: num,
                unit: u_num,
                citations: c_num,
                ..
            },
            XbrlMetricValue::Available {
                value: den,
                unit: u_den,
                citations: c_den,
                ..
            },
        ) => {
            if !u_num.eq_ignore_ascii_case(u_den) {
                return XbrlMetricValue::unavailable(format!(
                    "incompatible units for derived {label} ({u_num} vs {u_den})"
                ));
            }
            if *den <= 0.0 || !den.is_finite() {
                return XbrlMetricValue::unavailable(format!(
                    "{label} denominator is zero or non-positive"
                ));
            }
            let pct = (num / den) * 100.0;
            if !pct.is_finite() {
                return XbrlMetricValue::unavailable(format!("non-finite derived {label}"));
            }
            let mut citations = c_num.clone();
            citations.extend(c_den.iter().cloned());
            XbrlMetricValue::Available {
                value: pct,
                unit: "pct".to_string(),
                derivation: XbrlDerivation::Derived,
                citations,
            }
        }
        _ => XbrlMetricValue::unavailable(format!("{label} components unavailable")),
    }
}

fn derive_yoy_pct(
    current: &XbrlMetricValue,
    prior: &XbrlMetricValue,
    label: &str,
) -> XbrlMetricValue {
    match (current, prior) {
        (
            XbrlMetricValue::Available {
                value: cur,
                unit: u_cur,
                citations: c_cur,
                ..
            },
            XbrlMetricValue::Available {
                value: prev,
                unit: u_prev,
                citations: c_prev,
                ..
            },
        ) => {
            if !u_cur.eq_ignore_ascii_case(u_prev) {
                return XbrlMetricValue::unavailable(format!(
                    "incompatible units for {label} ({u_cur} vs {u_prev})"
                ));
            }
            if prev.abs() < f64::EPSILON || !prev.is_finite() {
                return XbrlMetricValue::unavailable(format!("{label} prior baseline is zero"));
            }
            let pct = ((cur - prev) / prev.abs()) * 100.0;
            if !pct.is_finite() {
                return XbrlMetricValue::unavailable(format!("non-finite {label}"));
            }
            let mut citations = c_cur.clone();
            citations.extend(c_prev.iter().cloned());
            XbrlMetricValue::Available {
                value: pct,
                unit: "pct".to_string(),
                derivation: XbrlDerivation::Derived,
                citations,
            }
        }
        _ => XbrlMetricValue::unavailable(format!("{label} prior-year value unavailable")),
    }
}

fn attach_yoy_growth(
    periods: &mut [NormalizedFinancialPeriod],
    yoy_day_window: std::ops::RangeInclusive<i64>,
) {
    let snapshots: Vec<(NaiveDate, NormalizedFinancialPeriod)> = periods
        .iter()
        .filter_map(|p| parse_iso_date(&p.period_end).map(|d| (d, p.clone())))
        .collect();

    for (idx, period) in periods.iter_mut().enumerate() {
        let Some(cur_end) = parse_iso_date(&period.period_end) else {
            continue;
        };
        let prior = snapshots
            .iter()
            .enumerate()
            .find_map(|(j, (prev_end, snap))| {
                if j == idx {
                    return None;
                }
                let days = cur_end.signed_duration_since(*prev_end).num_days();
                if yoy_day_window.contains(&days) {
                    Some(snap)
                } else {
                    None
                }
            });
        let Some(prev) = prior else {
            continue;
        };
        period.derived.revenue_yoy_pct = derive_yoy_pct(
            &period.income_statement.revenue,
            &prev.income_statement.revenue,
            "revenue_yoy_pct",
        );
        period.derived.operating_income_yoy_pct = derive_yoy_pct(
            &period.income_statement.operating_income,
            &prev.income_statement.operating_income,
            "operating_income_yoy_pct",
        );
        period.derived.net_income_yoy_pct = derive_yoy_pct(
            &period.income_statement.net_income,
            &prev.income_statement.net_income,
            "net_income_yoy_pct",
        );
        period.derived.fcf_yoy_pct = derive_yoy_pct(
            &period.cash_flow.free_cash_flow,
            &prev.cash_flow.free_cash_flow,
            "fcf_yoy_pct",
        );
    }
}

fn compute_ttm(
    annual: &[NormalizedFinancialPeriod],
    quarterly: &[NormalizedFinancialPeriod],
    ytd_facts: &BTreeMap<(ConceptId, NaiveDate, NaiveDate, String), SelectedFact>,
    selected_instant: &BTreeMap<(NaiveDate, ConceptId), SelectedFact>,
) -> Option<NormalizedFinancialPeriod> {
    // Path 1: Sum 4 contiguous, non-overlapping quarters covering 350..=380 total days.
    if quarterly.len() >= 4 {
        let slice = &quarterly[..4];
        let contiguous = (0..3).all(|i| {
            let cur_start = slice[i].period_start.as_deref().and_then(parse_iso_date);
            let prev_end = parse_iso_date(&slice[i + 1].period_end);
            match (cur_start, prev_end) {
                (Some(cs), Some(pe)) => {
                    let gap = cs.signed_duration_since(pe).num_days();
                    (0..=7).contains(&gap)
                }
                _ => false,
            }
        });
        if let (true, Some(latest_end), Some(oldest_start)) = (
            contiguous,
            parse_iso_date(&slice[0].period_end),
            slice[3].period_start.as_deref().and_then(parse_iso_date),
        ) {
            let span = latest_end.signed_duration_since(oldest_start).num_days();
            if (350..=380).contains(&span) {
                let sum_four = |get: fn(&NormalizedFinancialPeriod) -> &XbrlMetricValue,
                                label: &str| {
                    let metrics: Vec<&XbrlMetricValue> = slice.iter().map(get).collect();
                    combine_four_quarters(&metrics, label)
                };
                let revenue = sum_four(|p| &p.income_statement.revenue, "ttm_revenue");
                let cost_of_revenue = sum_four(
                    |p| &p.income_statement.cost_of_revenue,
                    "ttm_cost_of_revenue",
                );
                let gross_profit = {
                    let direct = sum_four(|p| &p.income_statement.gross_profit, "ttm_gross_profit");
                    if direct.is_available() {
                        direct
                    } else {
                        derive_difference(&revenue, &cost_of_revenue, "ttm_gross_profit")
                    }
                };
                let operating_income = sum_four(
                    |p| &p.income_statement.operating_income,
                    "ttm_operating_income",
                );
                let net_income = sum_four(|p| &p.income_statement.net_income, "ttm_net_income");
                let eps_basic = sum_four(|p| &p.income_statement.eps_basic, "ttm_eps_basic");
                let eps_diluted = sum_four(|p| &p.income_statement.eps_diluted, "ttm_eps_diluted");
                let operating_cash_flow = sum_four(
                    |p| &p.cash_flow.operating_cash_flow,
                    "ttm_operating_cash_flow",
                );
                let capital_expenditures = sum_four(
                    |p| &p.cash_flow.capital_expenditures,
                    "ttm_capital_expenditures",
                );
                let free_cash_flow = derive_fcf(&operating_cash_flow, &capital_expenditures);

                let latest = &slice[0];
                let gross_margin_pct =
                    derive_ratio_pct(&gross_profit, &revenue, "gross_margin_pct");
                let operating_margin_pct =
                    derive_ratio_pct(&operating_income, &revenue, "operating_margin_pct");
                let net_margin_pct = derive_ratio_pct(&net_income, &revenue, "net_margin_pct");
                let fcf_margin_pct = derive_ratio_pct(&free_cash_flow, &revenue, "fcf_margin_pct");

                return Some(NormalizedFinancialPeriod {
                    period_kind: XbrlPeriodKind::Ttm,
                    period_start: Some(oldest_start.format("%Y-%m-%d").to_string()),
                    period_end: latest.period_end.clone(),
                    fiscal_year: latest.fiscal_year,
                    fiscal_period: Some("TTM".to_string()),
                    currency: latest.currency.clone(),
                    income_statement: IncomeStatement {
                        revenue,
                        cost_of_revenue,
                        gross_profit,
                        operating_income,
                        net_income,
                        eps_basic,
                        eps_diluted,
                    },
                    balance_sheet: latest.balance_sheet.clone(),
                    cash_flow: CashFlowStatement {
                        operating_cash_flow,
                        capital_expenditures,
                        free_cash_flow,
                    },
                    derived: DerivedMarginsAndGrowth {
                        gross_margin_pct,
                        operating_margin_pct,
                        net_margin_pct,
                        fcf_margin_pct,
                        revenue_yoy_pct: XbrlMetricValue::unavailable("TTM YoY unavailable"),
                        operating_income_yoy_pct: XbrlMetricValue::unavailable(
                            "TTM YoY unavailable",
                        ),
                        net_income_yoy_pct: XbrlMetricValue::unavailable("TTM YoY unavailable"),
                        fcf_yoy_pct: XbrlMetricValue::unavailable("TTM YoY unavailable"),
                    },
                });
            }
        }
    }

    // Path 2: latest_FY + latest_YTD (or Q1) - prior_YTD (or prior_Q1) aligned
    // strictly to `latest_fy`'s currency unit.
    let latest_fy = annual.first()?;
    let fy_end = parse_iso_date(&latest_fy.period_end)?;
    let fy_start = latest_fy.period_start.as_deref().and_then(parse_iso_date)?;
    let fy_currency = latest_fy.currency.as_deref();

    let unit_matches_fy = |unit_key: &str| -> bool {
        match fy_currency {
            Some(c) => unit_key.eq_ignore_ascii_case(c),
            None => true,
        }
    };

    let latest_ytd_end = ytd_facts
        .keys()
        .filter(|(c, start, end, unit_key)| {
            *c == ConceptId::Revenue
                && unit_matches_fy(unit_key)
                && *end > fy_end
                && (*start - fy_end).num_days().abs() <= 7
        })
        .map(|(_, _, end, _)| *end)
        .max()?;

    let calc_fy_plus_ytd = |c: ConceptId, fy_metric: &XbrlMetricValue| -> XbrlMetricValue {
        let XbrlMetricValue::Available {
            value: fy_val,
            unit: fy_unit,
            citations: fy_cit,
            ..
        } = fy_metric
        else {
            return XbrlMetricValue::unavailable("latest FY baseline unavailable for TTM");
        };
        let target_unit_group = fy_unit
            .split_once('/')
            .map(|(curr, _)| curr)
            .unwrap_or(fy_unit.as_str());
        let cur_ytd = ytd_facts
            .iter()
            .filter(|((kc, start, end, unit_key), _)| {
                *kc == c
                    && unit_key.eq_ignore_ascii_case(target_unit_group)
                    && *end == latest_ytd_end
                    && (*start - fy_end).num_days().abs() <= 7
            })
            .map(|(_, v)| v)
            .max_by(|a, b| compare_facts(&a.fact, &b.fact));
        let prev_ytd = ytd_facts
            .iter()
            .filter(|((kc, start, end, unit_key), _)| {
                if *kc != c || !unit_key.eq_ignore_ascii_case(target_unit_group) {
                    return false;
                }
                let start_delta = (*start - fy_start).num_days().abs();
                let end_delta = latest_ytd_end.signed_duration_since(*end).num_days();
                start_delta <= 7 && (350..=380).contains(&end_delta)
            })
            .map(|(_, v)| v)
            .max_by(|a, b| compare_facts(&a.fact, &b.fact));
        let (Some(cur), Some(prev)) = (cur_ytd, prev_ytd) else {
            return XbrlMetricValue::unavailable("matching current/prior YTD absent for TTM");
        };
        if !fy_unit.eq_ignore_ascii_case(&cur.fact.unit)
            || !fy_unit.eq_ignore_ascii_case(&prev.fact.unit)
        {
            return XbrlMetricValue::unavailable("incompatible currencies in FY+YTD-priorYTD TTM");
        }
        let val = fy_val + cur.fact.value - prev.fact.value;
        if !val.is_finite() {
            return XbrlMetricValue::unavailable("non-finite TTM value");
        }
        let mut citations = fy_cit.clone();
        citations.push(cur.to_citation());
        citations.push(prev.to_citation());
        XbrlMetricValue::Available {
            value: val,
            unit: fy_unit.clone(),
            derivation: XbrlDerivation::Derived,
            citations,
        }
    };

    let revenue = calc_fy_plus_ytd(ConceptId::Revenue, &latest_fy.income_statement.revenue);
    if !revenue.is_available() {
        return None;
    }
    let cost_of_revenue = calc_fy_plus_ytd(
        ConceptId::CostOfRevenue,
        &latest_fy.income_statement.cost_of_revenue,
    );
    let gross_profit = {
        let direct = calc_fy_plus_ytd(
            ConceptId::GrossProfit,
            &latest_fy.income_statement.gross_profit,
        );
        if direct.is_available() {
            direct
        } else {
            derive_difference(&revenue, &cost_of_revenue, "ttm_gross_profit")
        }
    };
    let operating_income = calc_fy_plus_ytd(
        ConceptId::OperatingIncome,
        &latest_fy.income_statement.operating_income,
    );
    let net_income = calc_fy_plus_ytd(ConceptId::NetIncome, &latest_fy.income_statement.net_income);
    let eps_basic = calc_fy_plus_ytd(ConceptId::EpsBasic, &latest_fy.income_statement.eps_basic);
    let eps_diluted = calc_fy_plus_ytd(
        ConceptId::EpsDiluted,
        &latest_fy.income_statement.eps_diluted,
    );
    let operating_cash_flow = calc_fy_plus_ytd(
        ConceptId::OperatingCashFlow,
        &latest_fy.cash_flow.operating_cash_flow,
    );
    let capital_expenditures = calc_fy_plus_ytd(
        ConceptId::CapitalExpenditures,
        &latest_fy.cash_flow.capital_expenditures,
    );
    let free_cash_flow = derive_fcf(&operating_cash_flow, &capital_expenditures);

    let inst = |c: ConceptId| selected_instant.get(&(latest_ytd_end, c));
    let bs_period = build_period(
        XbrlPeriodKind::Ttm,
        latest_ytd_end,
        DurationBucket::Annual,
        &BTreeMap::new(),
        selected_instant,
    );
    let gross_margin_pct = derive_ratio_pct(&gross_profit, &revenue, "gross_margin_pct");
    let operating_margin_pct =
        derive_ratio_pct(&operating_income, &revenue, "operating_margin_pct");
    let net_margin_pct = derive_ratio_pct(&net_income, &revenue, "net_margin_pct");
    let fcf_margin_pct = derive_ratio_pct(&free_cash_flow, &revenue, "fcf_margin_pct");

    let ttm_start = latest_ytd_end
        .checked_sub_months(chrono::Months::new(12))
        .map(|d| d.format("%Y-%m-%d").to_string());
    let currency = inst(ConceptId::TotalAssets)
        .and_then(|s| s.fact.currency.clone())
        .or_else(|| latest_fy.currency.clone());

    Some(NormalizedFinancialPeriod {
        period_kind: XbrlPeriodKind::Ttm,
        period_start: ttm_start,
        period_end: latest_ytd_end.format("%Y-%m-%d").to_string(),
        fiscal_year: None,
        fiscal_period: Some("TTM".to_string()),
        currency,
        income_statement: IncomeStatement {
            revenue,
            cost_of_revenue,
            gross_profit,
            operating_income,
            net_income,
            eps_basic,
            eps_diluted,
        },
        balance_sheet: bs_period.balance_sheet,
        cash_flow: CashFlowStatement {
            operating_cash_flow,
            capital_expenditures,
            free_cash_flow,
        },
        derived: DerivedMarginsAndGrowth {
            gross_margin_pct,
            operating_margin_pct,
            net_margin_pct,
            fcf_margin_pct,
            revenue_yoy_pct: XbrlMetricValue::unavailable("TTM YoY unavailable"),
            operating_income_yoy_pct: XbrlMetricValue::unavailable("TTM YoY unavailable"),
            net_income_yoy_pct: XbrlMetricValue::unavailable("TTM YoY unavailable"),
            fcf_yoy_pct: XbrlMetricValue::unavailable("TTM YoY unavailable"),
        },
    })
}

fn combine_four_quarters(metrics: &[&XbrlMetricValue], label: &str) -> XbrlMetricValue {
    let mut total = 0.0f64;
    let mut unit: Option<String> = None;
    let mut citations = Vec::new();
    for m in metrics {
        match m {
            XbrlMetricValue::Available {
                value,
                unit: u,
                citations: c,
                ..
            } => {
                match &unit {
                    None => unit = Some(u.clone()),
                    Some(existing) if !existing.eq_ignore_ascii_case(u) => {
                        return XbrlMetricValue::unavailable(format!(
                            "incompatible units across quarters for {label} ({existing} vs {u})"
                        ));
                    }
                    _ => {}
                }
                total += value;
                citations.extend(c.iter().cloned());
            }
            XbrlMetricValue::Unavailable { .. } => {
                return XbrlMetricValue::unavailable(format!(
                    "missing quarter prevented {label} computation"
                ));
            }
        }
    }
    if !total.is_finite() {
        return XbrlMetricValue::unavailable(format!("non-finite {label}"));
    }
    XbrlMetricValue::Available {
        value: total,
        unit: unit.unwrap_or_default(),
        derivation: XbrlDerivation::Derived,
        citations,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn restatements_select_latest_filed_and_track_superseded_accessions() {
        let payload = json!({
            "cik": 320193,
            "entityName": "Acme Corp",
            "facts": {
                "us-gaap": {
                    "Revenues": {
                        "units": {
                            "USD": [
                                {
                                    "start": "2024-01-01", "end": "2024-12-31", "val": 1000.0,
                                    "accn": "0000320193-25-000010", "fy": 2024, "fp": "FY",
                                    "form": "10-K", "filed": "2025-02-10"
                                },
                                {
                                    "start": "2024-01-01", "end": "2024-12-31", "val": 1050.0,
                                    "accn": "0000320193-25-000099", "fy": 2024, "fp": "FY",
                                    "form": "10-K/A", "filed": "2025-05-01"
                                },
                                {
                                    "start": "2024-01-01", "end": "2024-12-31", "val": 1060.0,
                                    "accn": "0000320193-26-000012", "fy": 2025, "fp": "FY",
                                    "form": "10-K", "filed": "2026-02-12"
                                },
                                {
                                    "start": "2025-01-01", "end": "2025-12-31", "val": 1200.0,
                                    "accn": "0000320193-26-000012", "fy": 2025, "fp": "FY",
                                    "form": "10-K", "filed": "2026-02-12"
                                }
                            ]
                        }
                    },
                    "CostOfRevenue": {
                        "units": {
                            "USD": [
                                {
                                    "start": "2025-01-01", "end": "2025-12-31", "val": 480.0,
                                    "accn": "0000320193-26-000012", "fy": 2025, "fp": "FY",
                                    "form": "10-K", "filed": "2026-02-12"
                                }
                            ]
                        }
                    },
                    "NetCashProvidedByUsedInOperatingActivities": {
                        "units": {
                            "USD": [
                                {
                                    "start": "2025-01-01", "end": "2025-12-31", "val": 350.0,
                                    "accn": "0000320193-26-000012", "fy": 2025, "fp": "FY",
                                    "form": "10-K", "filed": "2026-02-12"
                                }
                            ]
                        }
                    },
                    "PaymentsToAcquirePropertyPlantAndEquipment": {
                        "units": {
                            "USD": [
                                {
                                    "start": "2025-01-01", "end": "2025-12-31", "val": 50.0,
                                    "accn": "0000320193-26-000012", "fy": 2025, "fp": "FY",
                                    "form": "10-K", "filed": "2026-02-12"
                                }
                            ]
                        }
                    }
                }
            }
        });

        let norm = normalize_companyfacts_json(&payload.to_string()).expect("normalized");
        assert_eq!(norm.cik, "0000320193");
        assert_eq!(norm.annual.len(), 2);

        let fy25 = &norm.annual[0];
        assert_eq!(fy25.period_end, "2025-12-31");
        assert_eq!(fy25.income_statement.revenue.value(), Some(1200.0));
        assert_eq!(fy25.income_statement.gross_profit.value(), Some(720.0));
        assert_eq!(fy25.derived.gross_margin_pct.value(), Some(60.0));
        assert_eq!(fy25.cash_flow.free_cash_flow.value(), Some(300.0));
        assert_eq!(fy25.derived.fcf_margin_pct.value(), Some(25.0));

        let fy24 = &norm.annual[1];
        assert_eq!(fy24.period_end, "2024-12-31");
        assert_eq!(fy24.fiscal_year, Some(2024));
        assert_eq!(fy24.fiscal_period.as_deref(), Some("FY"));
        assert_eq!(fy24.income_statement.revenue.value(), Some(1060.0));
        let cit = &fy24.income_statement.revenue.citations()[0];
        assert_eq!(cit.accession_number, "0000320193-26-000012");
        assert!(cit.restated);
        assert_eq!(cit.superseded_accessions.len(), 2);
        assert_eq!(cit.tag, "Revenues");
        assert_eq!(cit.taxonomy, "us-gaap");
        assert_eq!(cit.unit, "USD");

        // YoY growth computed against restated FY24 revenue.
        let yoy = fy25.derived.revenue_yoy_pct.value().expect("yoy");
        let expected_yoy = ((1200.0 - 1060.0) / 1060.0) * 100.0;
        assert!((yoy - expected_yoy).abs() < 1e-6);

        // Absent concepts stay explicitly Unavailable (never zero-filled).
        assert!(!fy25.balance_sheet.total_assets.is_available());
        assert!(!fy25.income_statement.eps_diluted.is_available());
    }

    #[test]
    fn fiscal_year_end_shift_excludes_stub_and_avoids_collisions() {
        let payload = json!({
            "cik": "0001234567",
            "entityName": "ShiftCo",
            "facts": {
                "us-gaap": {
                    "Revenues": {
                        "units": {
                            "USD": [
                                {
                                    "start": "2023-01-01", "end": "2023-12-31", "val": 800.0,
                                    "accn": "0001234567-24-000001", "fy": 2023, "fp": "FY",
                                    "form": "10-K", "filed": "2024-02-20"
                                },
                                {
                                    // 31-day transition stub should be excluded from annual/quarterly.
                                    "start": "2024-01-01", "end": "2024-01-31", "val": 60.0,
                                    "accn": "0001234567-24-000005", "fy": 2024, "fp": "FY",
                                    "form": "10-K", "filed": "2024-03-15"
                                },
                                {
                                    "start": "2024-02-01", "end": "2025-01-31", "val": 920.0,
                                    "accn": "0001234567-25-000001", "fy": 2024, "fp": "FY",
                                    "form": "10-K", "filed": "2025-03-20"
                                }
                            ]
                        }
                    }
                }
            }
        });
        let norm = normalize_companyfacts_json(&payload.to_string()).expect("norm");
        assert_eq!(norm.annual.len(), 2);
        assert_eq!(norm.annual[0].period_end, "2025-01-31");
        assert_eq!(norm.annual[0].income_statement.revenue.value(), Some(920.0));
        assert_eq!(norm.annual[1].period_end, "2023-12-31");
        assert_eq!(norm.annual[1].income_statement.revenue.value(), Some(800.0));
    }

    #[test]
    fn mixed_units_never_combine_in_derived_metrics() {
        let payload = json!({
            "cik": "0000000042",
            "entityName": "MultiUnit",
            "facts": {
                "us-gaap": {
                    "Revenues": {
                        "units": {
                            "USD": [{
                                "start": "2025-01-01", "end": "2025-12-31", "val": 500.0,
                                "accn": "0000000042-26-000001", "fy": 2025, "fp": "FY",
                                "form": "10-K", "filed": "2026-02-01"
                            }]
                        }
                    },
                    "CostOfRevenue": {
                        "units": {
                            "EUR": [{
                                "start": "2025-01-01", "end": "2025-12-31", "val": 200.0,
                                "accn": "0000000042-26-000001", "fy": 2025, "fp": "FY",
                                "form": "10-K", "filed": "2026-02-01"
                            }]
                        }
                    },
                    "EarningsPerShareDiluted": {
                        "units": {
                            "USD/shares": [{
                                "start": "2025-01-01", "end": "2025-12-31", "val": 2.5,
                                "accn": "0000000042-26-000001", "fy": 2025, "fp": "FY",
                                "form": "10-K", "filed": "2026-02-01"
                            }]
                        }
                    },
                    "WeightedAverageNumberOfDilutedSharesOutstanding": {
                        "units": {
                            "shares": [{
                                "start": "2025-01-01", "end": "2025-12-31", "val": 100.0,
                                "accn": "0000000042-26-000001", "fy": 2025, "fp": "FY",
                                "form": "10-K", "filed": "2026-02-01"
                            }]
                        }
                    }
                }
            }
        });
        let norm = normalize_companyfacts_json(&payload.to_string()).expect("norm");
        let fy = &norm.annual[0];
        assert_eq!(fy.income_statement.revenue.unit(), Some("USD"));
        assert_eq!(fy.income_statement.cost_of_revenue.unit(), Some("EUR"));
        assert!(!fy.income_statement.gross_profit.is_available());
        assert_eq!(fy.income_statement.eps_diluted.unit(), Some("USD/shares"));
        assert_eq!(fy.balance_sheet.diluted_shares.unit(), Some("shares"));
    }

    #[test]
    fn ttm_from_four_contiguous_quarters_and_fy_plus_ytd_fallback() {
        let q_payload = json!({
            "cik": "0000000099",
            "entityName": "QuarterCo",
            "facts": {
                "us-gaap": {
                    "Revenues": {
                        "units": {
                            "USD": [
                                {"start": "2025-01-01", "end": "2025-03-31", "val": 100.0, "accn": "0000000099-25-000001", "fy": 2025, "fp": "Q1", "form": "10-Q", "filed": "2025-05-01"},
                                {"start": "2025-04-01", "end": "2025-06-30", "val": 110.0, "accn": "0000000099-25-000002", "fy": 2025, "fp": "Q2", "form": "10-Q", "filed": "2025-08-01"},
                                {"start": "2025-07-01", "end": "2025-09-30", "val": 120.0, "accn": "0000000099-25-000003", "fy": 2025, "fp": "Q3", "form": "10-Q", "filed": "2025-11-01"},
                                {"start": "2025-10-01", "end": "2025-12-31", "val": 130.0, "accn": "0000000099-26-000001", "fy": 2025, "fp": "FY", "form": "10-K", "filed": "2026-02-15"}
                            ]
                        }
                    }
                }
            }
        });
        let norm = normalize_companyfacts_json(&q_payload.to_string()).expect("norm");
        let ttm = norm.ttm.expect("ttm");
        assert_eq!(ttm.income_statement.revenue.value(), Some(460.0));
        assert_eq!(ttm.income_statement.revenue.citations().len(), 4);

        let ytd_payload = json!({
            "cik": "0000000100",
            "entityName": "YtdCo",
            "facts": {
                "us-gaap": {
                    "Revenues": {
                        "units": {
                            "USD": [
                                {"start": "2025-01-01", "end": "2025-12-31", "val": 1000.0, "accn": "0000000100-26-000001", "fy": 2025, "fp": "FY", "form": "10-K", "filed": "2026-02-15"},
                                {"start": "2025-01-01", "end": "2025-06-30", "val": 400.0, "accn": "0000000100-25-000002", "fy": 2025, "fp": "Q2", "form": "10-Q", "filed": "2025-08-01"},
                                {"start": "2026-01-01", "end": "2026-06-30", "val": 520.0, "accn": "0000000100-26-000002", "fy": 2026, "fp": "Q2", "form": "10-Q", "filed": "2026-08-01"}
                            ]
                        }
                    }
                }
            }
        });
        let ytd_norm = normalize_companyfacts_json(&ytd_payload.to_string()).expect("ytd norm");
        let ytd_ttm = ytd_norm.ttm.expect("ytd ttm");
        assert_eq!(ytd_ttm.income_statement.revenue.value(), Some(1120.0));
        assert_eq!(ytd_ttm.income_statement.revenue.citations().len(), 3);
    }

    #[test]
    fn oversize_and_malformed_payloads_fail_closed() {
        assert!(matches!(
            normalize_companyfacts_json_bounded("{}", 1),
            Err(SecXbrlError::PayloadTooLarge { .. })
        ));
        assert!(matches!(
            normalize_companyfacts_json("not json"),
            Err(SecXbrlError::MalformedJson { .. })
        ));
        assert!(matches!(
            normalize_companyfacts_json(r#"{"cik":"abc","facts":{}}"#),
            Err(SecXbrlError::InvalidCik { .. })
        ));
    }

    #[test]
    fn unchanged_comparatives_are_not_flagged_as_restated_and_q4_not_labeled_fy() {
        let payload = json!({
            "cik": "0000000201",
            "entityName": "CompCo",
            "facts": {
                "us-gaap": {
                    "Revenues": {
                        "units": {
                            "USD": [
                                {"start": "2024-01-01", "end": "2024-12-31", "val": 1000.0, "accn": "0000000201-25-000001", "fy": 2024, "fp": "FY", "form": "10-K", "filed": "2025-02-10"},
                                {"start": "2024-01-01", "end": "2024-12-31", "val": 1000.0, "accn": "0000000201-26-000001", "fy": 2025, "fp": "FY", "form": "10-K", "filed": "2026-02-10"},
                                {"start": "2025-10-01", "end": "2025-12-31", "val": 280.0, "accn": "0000000201-26-000001", "fy": 2025, "fp": "FY", "form": "10-K", "filed": "2026-02-10"}
                            ]
                        }
                    }
                }
            }
        });
        let norm = normalize_companyfacts_json(&payload.to_string()).expect("norm");
        let fy24 = &norm.annual[0];
        assert_eq!(fy24.fiscal_year, Some(2024));
        let cit = &fy24.income_statement.revenue.citations()[0];
        assert!(
            !cit.restated,
            "unchanged comparative must not set restated=true"
        );
        assert!(cit.superseded_accessions.is_empty());

        let q4 = &norm.quarterly[0];
        assert_eq!(q4.fiscal_period.as_deref(), Some("Q4"));
    }

    #[test]
    fn ttm_rejects_overlapping_quarters_and_supports_q1_and_multicurrency_ytd() {
        let overlap_payload = json!({
            "cik": "0000000202",
            "entityName": "OverlapCo",
            "facts": {
                "us-gaap": {
                    "Revenues": {
                        "units": {
                            "USD": [
                                {"start": "2025-01-01", "end": "2025-03-31", "val": 100.0, "accn": "0000000202-25-000001", "fy": 2025, "fp": "Q1", "form": "10-Q", "filed": "2025-05-01"},
                                {"start": "2025-07-01", "end": "2025-09-30", "val": 120.0, "accn": "0000000202-25-000002", "fy": 2025, "fp": "Q3", "form": "10-Q", "filed": "2025-11-01"},
                                {"start": "2025-08-15", "end": "2025-11-15", "val": 125.0, "accn": "0000000202-25-000003", "fy": 2025, "fp": "Q3", "form": "10-Q", "filed": "2025-12-01"},
                                {"start": "2025-10-01", "end": "2025-12-31", "val": 130.0, "accn": "0000000202-26-000001", "fy": 2025, "fp": "FY", "form": "10-K", "filed": "2026-02-15"}
                            ]
                        }
                    }
                }
            }
        });
        let overlap_norm = normalize_companyfacts_json(&overlap_payload.to_string()).expect("norm");
        assert!(
            overlap_norm.ttm.is_none(),
            "non-contiguous overlapping quarters must not yield TTM"
        );

        // Multi-currency YTD + standalone Q1 fallback (FY + Q1 - prior Q1).
        let q1_payload = json!({
            "cik": "0000000203",
            "entityName": "Q1Co",
            "facts": {
                "us-gaap": {
                    "Revenues": {
                        "units": {
                            "USD": [
                                {"start": "2025-01-01", "end": "2025-12-31", "val": 1000.0, "accn": "0000000203-26-000001", "fy": 2025, "fp": "FY", "form": "10-K", "filed": "2026-02-15"},
                                {"start": "2025-01-01", "end": "2025-03-31", "val": 200.0, "accn": "0000000203-25-000002", "fy": 2025, "fp": "Q1", "form": "10-Q", "filed": "2025-05-01"},
                                {"start": "2026-01-01", "end": "2026-03-31", "val": 260.0, "accn": "0000000203-26-000002", "fy": 2026, "fp": "Q1", "form": "10-Q", "filed": "2026-05-01"}
                            ],
                            "ZZZ": [
                                {"start": "2026-01-01", "end": "2026-03-31", "val": 9999.0, "accn": "0000000203-26-000099", "fy": 2026, "fp": "Q1", "form": "10-Q", "filed": "2026-05-02"}
                            ]
                        }
                    }
                }
            }
        });
        let q1_norm = normalize_companyfacts_json(&q1_payload.to_string()).expect("q1 norm");
        let ttm = q1_norm.ttm.expect("Q1 fallback TTM should succeed");
        assert_eq!(ttm.income_statement.revenue.value(), Some(1060.0));
        assert_eq!(ttm.income_statement.revenue.unit(), Some("USD"));
    }
}
