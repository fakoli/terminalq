//! Local Catalyst Calendar feed aggregator (PRD-15 `R007` / `T1507`).
//!
//! Aggregates:
//! - Official Federal Reserve (FOMC) and U.S. Bureau of Labor Statistics (BLS)
//!   release schedules from PRD-12 (`crate::adapters::release_calendar`).
//! - Estimated next-filing windows derived from historical SEC EDGAR
//!   `10-Q` / `10-K` / `8-K` filing cadences — **always** tagged with
//!   `confidence: "estimated_from_filing_history"` and never asserting a
//!   confirmed issuer announcement date.
//! - Optional opt-in BYO calendar dates for room-explicitly watched tickers
//!   (and portfolio-held tickers **only** when the room's PRD-13 portfolio
//!   bot-read `ServiceBinding` grant is explicitly active).
//!
//! All timestamps are strictly normalized to and emitted in RFC3339 UTC
//! (`YYYY-MM-DDTHH:MM:SSZ`). Synthetic mode uses deterministic local fixtures
//! with zero external network calls.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Duration, NaiveDate, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::adapters::release_calendar::{
    ReleaseAgency, ReleaseCalendarEvent, parse_release_calendar_json,
};
use crate::adapters::sec_edgar::SecFormType;
use crate::optional_provider::LicenseClass;
use crate::portfolio_ingest::{reject_duplicate_json_keys, validate_symbol};

/// Default forward lookahead horizon in days matching `contracts/examples/catalysts.json`.
pub const DEFAULT_CATALYST_HORIZON_DAYS: u16 = 60;

/// Minimum allowed forward lookahead horizon in days.
pub const MIN_CATALYST_HORIZON_DAYS: u16 = 1;

/// Maximum allowed forward lookahead horizon in days.
pub const MAX_CATALYST_HORIZON_DAYS: u16 = 365;

/// Maximum watched tickers emitted in a room catalyst feed response.
pub const MAX_WATCHED_TICKERS: usize = 50;

/// Maximum catalyst items emitted in a single feed response.
pub const MAX_CATALYST_ITEMS: usize = 200;

/// Deterministic UTC reference timestamp used in synthetic mode.
pub const SYNTHETIC_CATALYSTS_NOW_RFC3339: &str = "2026-12-31T22:15:00Z";

/// Default synthetic watched tickers when a synthetic room has none configured.
pub const SYNTHETIC_DEFAULT_WATCHED_TICKERS: &[&str] = &["NVDA"];

const MIN_ESTIMATED_CADENCE_DAYS: i64 = 14;
const MAX_ESTIMATED_CADENCE_DAYS: i64 = 370;
const SEC_WINDOW_HALF_SPAN_DAYS: i64 = 2;

const DISCLAIMER_SEC_ESTIMATE: &str = "SEC filing windows marked estimated_from_filing_history are statistical cadence estimates, not confirmed issuer announcement dates.";
const DISCLAIMER_PORTFOLIO_GRANT: &str = "Portfolio-held tickers are omitted unless the room portfolio bot-read grant is explicitly enabled.";

/// Local catalyst event category matching `contracts/openapi.yaml` (`CatalystCategory`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CatalystCategory {
    Fomc,
    BlsMacro,
    SecFilingWindow,
    EarningsByo,
    CustomByo,
}

impl CatalystCategory {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fomc => "fomc",
            Self::BlsMacro => "bls_macro",
            Self::SecFilingWindow => "sec_filing_window",
            Self::EarningsByo => "earnings_byo",
            Self::CustomByo => "custom_byo",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "fomc" => Some(Self::Fomc),
            "bls_macro" => Some(Self::BlsMacro),
            "sec_filing_window" => Some(Self::SecFilingWindow),
            "earnings_byo" => Some(Self::EarningsByo),
            "custom_byo" => Some(Self::CustomByo),
            _ => None,
        }
    }
}

/// Explicit provenance confidence matching `contracts/openapi.yaml` (`CatalystConfidence`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CatalystConfidence {
    OfficialSchedule,
    EstimatedFromFilingHistory,
    UserSupplied,
}

impl CatalystConfidence {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OfficialSchedule => "official_schedule",
            Self::EstimatedFromFilingHistory => "estimated_from_filing_history",
            Self::UserSupplied => "user_supplied",
        }
    }
}

/// Origin authorizing inclusion of a catalyst in the room feed (`CatalystTickerOrigin`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CatalystTickerOrigin {
    MacroPublic,
    RoomWatched,
    PortfolioGranted,
}

impl CatalystTickerOrigin {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MacroPublic => "macro_public",
            Self::RoomWatched => "room_watched",
            Self::PortfolioGranted => "portfolio_granted",
        }
    }
}

/// Recommended slash research workflow verb (`ResearchWorkflowCommand`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecommendedWorkflow {
    Brief,
    Compare,
    Earnings,
    Macro,
}

/// Operating mode label matching `RoomCatalystsResponse.mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CatalystFeedMode {
    Synthetic,
    Live,
}

/// One upcoming catalyst event emitted strictly in RFC3339 UTC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalystEvent {
    pub catalyst_id: String,
    pub dedupe_key: String,
    pub category: CatalystCategory,
    pub title: String,
    pub ticker: Option<String>,
    pub ticker_origin: CatalystTickerOrigin,
    pub scheduled_at: String,
    pub window_start_at: Option<String>,
    pub window_end_at: Option<String>,
    pub confidence: CatalystConfidence,
    pub confidence_label: String,
    pub source_provider_id: String,
    pub license_class: LicenseClass,
    pub attribution_text: String,
    pub source_url: Option<String>,
    pub filing_cadence_basis: Option<String>,
    pub recommended_workflow: Option<RecommendedWorkflow>,
}

/// Complete room catalyst feed payload matching `RoomCatalystsResponse`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalystFeed {
    pub room_id: String,
    pub mode: CatalystFeedMode,
    pub generated_at: String,
    pub horizon_days: u16,
    pub portfolio_grant_active: bool,
    pub watched_tickers: Vec<String>,
    pub items: Vec<CatalystEvent>,
    pub total: usize,
    pub disclaimers: Vec<String>,
}

/// Historical SEC EDGAR filing record used to compute next-filing cadence estimates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoricalSecFiling {
    pub ticker: String,
    pub form_type: SecFormType,
    /// RFC3339 UTC timestamp (or `YYYY-MM-DD` date normalized to `21:00:00Z`).
    pub filed_at_utc: String,
    #[serde(default)]
    pub source_url: Option<String>,
}

/// Optional user-supplied (BYO) calendar catalyst input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ByoCatalystInput {
    pub title: String,
    #[serde(default)]
    pub ticker: Option<String>,
    pub category: CatalystCategory,
    pub scheduled_at_utc: String,
    #[serde(default)]
    pub window_start_at_utc: Option<String>,
    #[serde(default)]
    pub window_end_at_utc: Option<String>,
    #[serde(default)]
    pub source_url: Option<String>,
    #[serde(default)]
    pub attribution_text: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawByoCalendarFile {
    events: Vec<ByoCatalystInput>,
}

/// Input bundle for building a room's local catalyst feed.
#[derive(Debug, Clone)]
pub struct CatalystFeedRequest {
    pub room_id: String,
    pub mode: CatalystFeedMode,
    pub now: DateTime<Utc>,
    pub horizon_days: u16,
    pub watched_tickers: Vec<String>,
    pub portfolio_grant_active: bool,
    /// Portfolio-held tickers; strictly ignored whenever `portfolio_grant_active == false`.
    pub portfolio_tickers: Vec<String>,
    pub release_events: Vec<ReleaseCalendarEvent>,
    pub sec_filing_history: Vec<HistoricalSecFiling>,
    pub byo_entries: Vec<ByoCatalystInput>,
    pub filter_ticker: Option<String>,
    pub filter_category: Option<CatalystCategory>,
}

/// Fail-closed validation and parsing errors for the catalyst feed engine.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum CatalystError {
    #[error(
        "horizon_days must be between {MIN_CATALYST_HORIZON_DAYS} and {MAX_CATALYST_HORIZON_DAYS}, got {0}"
    )]
    InvalidHorizon(u16),

    #[error("invalid ticker symbol '{0}'")]
    InvalidTicker(String),

    #[error("invalid RFC3339 timestamp '{0}'")]
    InvalidTimestamp(String),

    #[error("invalid BYO calendar payload: {0}")]
    InvalidByoCalendar(String),
}

/// Parses an opt-in local BYO calendar JSON file with duplicate-key rejection
/// and strict schema validation.
pub fn parse_byo_calendar_json(raw_json: &str) -> Result<Vec<ByoCatalystInput>, CatalystError> {
    reject_duplicate_json_keys(raw_json)
        .map_err(|err| CatalystError::InvalidByoCalendar(err.to_string()))?;
    let parsed: RawByoCalendarFile = serde_json::from_str(raw_json)
        .map_err(|err| CatalystError::InvalidByoCalendar(err.to_string()))?;
    let mut validated = Vec::with_capacity(parsed.events.len());
    for entry in parsed.events {
        validate_byo_entry(&entry)?;
        validated.push(entry);
    }
    Ok(validated)
}

struct ValidatedByoEntry {
    title: String,
    ticker: Option<String>,
    category: CatalystCategory,
    scheduled_dt: DateTime<Utc>,
    window_start_dt: Option<DateTime<Utc>>,
    window_end_dt: Option<DateTime<Utc>>,
    source_url: Option<String>,
    attribution_text: String,
}

fn validate_byo_entry(entry: &ByoCatalystInput) -> Result<ValidatedByoEntry, CatalystError> {
    let title = entry.title.trim();
    if title.is_empty() || title.chars().count() > 200 {
        return Err(CatalystError::InvalidByoCalendar(
            "title must be 1..=200 non-blank characters".to_owned(),
        ));
    }
    if !matches!(
        entry.category,
        CatalystCategory::EarningsByo | CatalystCategory::CustomByo
    ) {
        return Err(CatalystError::InvalidByoCalendar(
            "BYO category must be earnings_byo or custom_byo".to_owned(),
        ));
    }
    let ticker = match entry.ticker.as_deref() {
        Some(raw) => Some(normalize_validated_ticker(raw)?),
        None => None,
    };
    let scheduled_dt = parse_rfc3339_utc(&entry.scheduled_at_utc)?;
    let window_start_dt = match entry.window_start_at_utc.as_deref() {
        Some(start) => {
            let start_dt = parse_rfc3339_utc(start)?;
            if start_dt > scheduled_dt {
                return Err(CatalystError::InvalidByoCalendar(
                    "window_start_at_utc must be <= scheduled_at_utc".to_owned(),
                ));
            }
            Some(start_dt)
        }
        None => None,
    };
    let window_end_dt = match entry.window_end_at_utc.as_deref() {
        Some(end) => {
            let end_dt = parse_rfc3339_utc(end)?;
            if end_dt < scheduled_dt {
                return Err(CatalystError::InvalidByoCalendar(
                    "window_end_at_utc must be >= scheduled_at_utc".to_owned(),
                ));
            }
            Some(end_dt)
        }
        None => None,
    };
    let source_url = match entry.source_url.as_deref() {
        Some(url) => {
            let trimmed = url.trim();
            if !trimmed.starts_with("https://") && !trimmed.starts_with("http://") {
                return Err(CatalystError::InvalidByoCalendar(
                    "source_url must use http:// or https://".to_owned(),
                ));
            }
            Some(trimmed.to_owned())
        }
        None => None,
    };
    let attribution_text = entry
        .attribution_text
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(320).collect::<String>())
        .unwrap_or_else(|| "User-supplied local BYO calendar entry.".to_owned());

    Ok(ValidatedByoEntry {
        title: title.to_owned(),
        ticker,
        category: entry.category,
        scheduled_dt,
        window_start_dt,
        window_end_dt,
        source_url,
        attribution_text,
    })
}

/// Validates and normalizes an uppercase market symbol (`^[A-Z0-9][A-Z0-9.-]{0,15}$`).
pub fn normalize_validated_ticker(raw: &str) -> Result<String, CatalystError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 16 {
        return Err(CatalystError::InvalidTicker(trimmed.to_owned()));
    }
    let upper = trimmed.to_ascii_uppercase();
    if validate_symbol(&upper, None, "ticker").is_err() {
        return Err(CatalystError::InvalidTicker(trimmed.to_owned()));
    }
    let mut bytes = upper.bytes();
    let Some(first) = bytes.next() else {
        return Err(CatalystError::InvalidTicker(trimmed.to_owned()));
    };
    if !matches!(first, b'A'..=b'Z' | b'0'..=b'9') {
        return Err(CatalystError::InvalidTicker(trimmed.to_owned()));
    }
    if !bytes.all(|b| matches!(b, b'A'..=b'Z' | b'0'..=b'9' | b'.' | b'-')) {
        return Err(CatalystError::InvalidTicker(trimmed.to_owned()));
    }
    Ok(upper)
}

/// Parses an RFC3339 timestamp and normalizes it to UTC.
pub fn parse_rfc3339_utc(raw: &str) -> Result<DateTime<Utc>, CatalystError> {
    DateTime::parse_from_rfc3339(raw.trim())
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|_| CatalystError::InvalidTimestamp(raw.to_owned()))
}

/// Parses either an RFC3339 timestamp or a `YYYY-MM-DD` filing date (normalized
/// to `21:00:00Z`, after US market close).
fn parse_filing_timestamp_utc(raw: &str) -> Result<DateTime<Utc>, CatalystError> {
    let trimmed = raw.trim();
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Ok(dt.with_timezone(&Utc));
    }
    if trimmed.len() == 10 {
        if let Ok(date) = NaiveDate::parse_from_str(trimmed, "%Y-%m-%d") {
            if let Some(naive_dt) = date.and_hms_opt(21, 0, 0) {
                return Ok(DateTime::<Utc>::from_naive_utc_and_offset(naive_dt, Utc));
            }
        }
    }
    Err(CatalystError::InvalidTimestamp(raw.to_owned()))
}

/// Formats a UTC `DateTime` strictly as `YYYY-MM-DDTHH:MM:SSZ`.
pub fn format_utc_rfc3339(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// Converts official PRD-12 FOMC/BLS [`ReleaseCalendarEvent`] items within
/// `[now, horizon_end]` into [`CatalystEvent`] entries.
pub fn catalysts_from_release_calendar(
    events: &[ReleaseCalendarEvent],
    now: DateTime<Utc>,
    horizon_end: DateTime<Utc>,
) -> Vec<CatalystEvent> {
    let mut out = Vec::new();
    for ev in events {
        let Ok(dt) = parse_rfc3339_utc(&ev.release_at_utc) else {
            continue;
        };
        if dt < now || dt > horizon_end {
            continue;
        }
        let date_compact = dt.format("%Y%m%d").to_string();
        let date_iso = dt.format("%Y-%m-%d").to_string();
        let slug = slugify_identifier_fragment(&ev.event_name, 28);
        let (category, catalyst_id, dedupe_key, confidence_label, provider_id, attribution, url) =
            match ev.agency {
                ReleaseAgency::Fomc => (
                    CatalystCategory::Fomc,
                    format!("cat_fomc_{slug}_{date_compact}"),
                    format!("fomc:{slug}:{date_iso}"),
                    "Official Federal Reserve schedule".to_owned(),
                    "fred".to_owned(),
                    "Board of Governors of the Federal Reserve System public FOMC calendar."
                        .to_owned(),
                    Some(format!(
                        "https://www.federalreserve.gov/monetarypolicy/fomccalendars.htm#{date_iso}"
                    )),
                ),
                ReleaseAgency::Bls => (
                    CatalystCategory::BlsMacro,
                    format!("cat_bls_{slug}_{date_compact}"),
                    format!("bls_macro:{slug}:{date_iso}"),
                    "Official BLS release schedule".to_owned(),
                    "bls".to_owned(),
                    "U.S. Bureau of Labor Statistics public release calendar.".to_owned(),
                    Some(format!(
                        "https://www.bls.gov/schedule/news_release/index.htm#{slug}-{date_iso}"
                    )),
                ),
            };
        out.push(CatalystEvent {
            catalyst_id,
            dedupe_key,
            category,
            title: ev.event_name.clone(),
            ticker: None,
            ticker_origin: CatalystTickerOrigin::MacroPublic,
            scheduled_at: format_utc_rfc3339(dt),
            window_start_at: None,
            window_end_at: None,
            confidence: CatalystConfidence::OfficialSchedule,
            confidence_label,
            source_provider_id: provider_id,
            license_class: LicenseClass::OpenGovernment,
            attribution_text: attribution,
            source_url: url,
            filing_cadence_basis: None,
            recommended_workflow: Some(RecommendedWorkflow::Macro),
        });
    }
    out
}

/// Estimates the next SEC filing window for `ticker` from historical `10-Q` /
/// `10-K` / `8-K` filing timestamps.
///
/// The emitted event **always** carries
/// `confidence: CatalystConfidence::EstimatedFromFilingHistory` and never
/// asserts a confirmed issuer announcement date.
pub fn estimate_next_sec_filing_window(
    ticker: &str,
    ticker_origin: CatalystTickerOrigin,
    history: &[HistoricalSecFiling],
    now: DateTime<Utc>,
    horizon_end: DateTime<Utc>,
) -> Result<Option<CatalystEvent>, CatalystError> {
    let normalized_ticker = normalize_validated_ticker(ticker)?;

    let mut periodic: Vec<(DateTime<Utc>, SecFormType, Option<String>)> = Vec::new();
    let mut all_forms: Vec<(DateTime<Utc>, SecFormType, Option<String>)> = Vec::new();

    for record in history {
        let Ok(rec_ticker) = normalize_validated_ticker(&record.ticker) else {
            continue;
        };
        if rec_ticker != normalized_ticker {
            continue;
        }
        let dt = parse_filing_timestamp_utc(&record.filed_at_utc)?;
        all_forms.push((dt, record.form_type, record.source_url.clone()));
        if matches!(
            record.form_type,
            SecFormType::Form10K | SecFormType::Form10Q
        ) {
            periodic.push((dt, record.form_type, record.source_url.clone()));
        }
    }

    let mut selected = if !periodic.is_empty() {
        periodic
    } else {
        all_forms
    };

    if selected.is_empty() {
        return Ok(None);
    }

    selected.sort_by_key(|(dt, _, _)| *dt);
    selected.dedup_by_key(|(dt, _, _)| *dt);

    let mut intervals_days: Vec<i64> = Vec::new();
    for pair in selected.windows(2) {
        let delta = (pair[1].0 - pair[0].0).num_days();
        if delta > 0 {
            intervals_days.push(delta);
        }
    }

    let last = selected.last().expect("selected is guaranteed non-empty");
    let last_dt = last.0;
    let last_form = last.1;
    let source_url = last.2.clone();

    let (cadence_days, basis) = if !intervals_days.is_empty() {
        let median = median_i64(&mut intervals_days)
            .clamp(MIN_ESTIMATED_CADENCE_DAYS, MAX_ESTIMATED_CADENCE_DAYS);
        let form_label = if selected
            .iter()
            .all(|(_, f, _)| matches!(f, SecFormType::Form10K | SecFormType::Form10Q))
        {
            "10-Q/10-K"
        } else {
            "10-Q/10-K/8-K"
        };
        (
            median,
            format!(
                "Median {median}-day interval across {} prior SEC {form_label} filings.",
                selected.len()
            ),
        )
    } else {
        let default_days = match last_form {
            SecFormType::Form10K => 365,
            SecFormType::Form10Q => 91,
            SecFormType::Form8K => 90,
        };
        (
            default_days,
            format!(
                "Default {default_days}-day cadence from 1 prior SEC {} filing.",
                last_form.as_str()
            ),
        )
    };

    let mut projected = last_dt + Duration::days(cadence_days);
    let mut steps = 0usize;
    while projected < now && steps < 32 {
        projected += Duration::days(cadence_days);
        steps += 1;
    }

    if projected < now || projected > horizon_end {
        return Ok(None);
    }

    let next_form_label = infer_next_form_label(&selected);
    let window_start = (projected - Duration::days(SEC_WINDOW_HALF_SPAN_DAYS))
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .expect("valid midnight");
    let window_end = (projected + Duration::days(SEC_WINDOW_HALF_SPAN_DAYS))
        .date_naive()
        .and_hms_opt(23, 59, 59)
        .expect("valid end of day");

    let window_start_utc = DateTime::<Utc>::from_naive_utc_and_offset(window_start, Utc);
    let window_end_utc = DateTime::<Utc>::from_naive_utc_and_offset(window_end, Utc);

    let ticker_slug = slugify_identifier_fragment(&normalized_ticker, 16);
    let date_compact = projected.format("%Y%m%d").to_string();
    let date_iso = projected.format("%Y-%m-%d").to_string();

    Ok(Some(CatalystEvent {
        catalyst_id: format!("cat_sec_{ticker_slug}_{date_compact}"),
        dedupe_key: format!("sec_filing_window:{normalized_ticker}:{date_iso}"),
        category: CatalystCategory::SecFilingWindow,
        title: format!("{normalized_ticker} Estimated Next {next_form_label} Filing Window"),
        ticker: Some(normalized_ticker),
        ticker_origin,
        scheduled_at: format_utc_rfc3339(projected),
        window_start_at: Some(format_utc_rfc3339(window_start_utc)),
        window_end_at: Some(format_utc_rfc3339(window_end_utc)),
        confidence: CatalystConfidence::EstimatedFromFilingHistory,
        confidence_label: "Estimated from historical SEC filing cadence".to_owned(),
        source_provider_id: "sec_edgar".to_owned(),
        license_class: LicenseClass::OpenGovernment,
        attribution_text: "Estimated from prior SEC EDGAR 10-Q/10-K/8-K filing timestamps; not a confirmed issuer earnings date.".to_owned(),
        source_url,
        filing_cadence_basis: Some(basis),
        recommended_workflow: Some(RecommendedWorkflow::Earnings),
    }))
}

fn infer_next_form_label(history: &[(DateTime<Utc>, SecFormType, Option<String>)]) -> &'static str {
    let trailing_10q = history
        .iter()
        .rev()
        .take_while(|(_, form, _)| *form == SecFormType::Form10Q)
        .count();
    if trailing_10q >= 3 {
        "Form 10-K"
    } else if history
        .iter()
        .any(|(_, form, _)| matches!(form, SecFormType::Form10K | SecFormType::Form10Q))
    {
        "Form 10-Q"
    } else {
        "Form 8-K"
    }
}

fn median_i64(values: &mut [i64]) -> i64 {
    values.sort_unstable();
    let len = values.len();
    if len == 0 {
        return 0;
    }
    if len % 2 == 1 {
        values[len / 2]
    } else {
        (values[len / 2 - 1] + values[len / 2] + 1) / 2
    }
}

/// Aggregates official FOMC/BLS schedules, historical SEC filing cadence
/// estimates, and optional BYO calendar entries into a deterministic room feed.
///
/// Portfolio-held tickers are strictly ignored unless
/// `req.portfolio_grant_active` is `true`.
pub fn build_catalyst_feed(req: &CatalystFeedRequest) -> Result<CatalystFeed, CatalystError> {
    if !(MIN_CATALYST_HORIZON_DAYS..=MAX_CATALYST_HORIZON_DAYS).contains(&req.horizon_days) {
        return Err(CatalystError::InvalidHorizon(req.horizon_days));
    }
    let filter_ticker = match req.filter_ticker.as_deref() {
        Some(raw) => Some(normalize_validated_ticker(raw)?),
        None => None,
    };

    let horizon_end = req.now + Duration::days(i64::from(req.horizon_days));

    let mut watched_set: BTreeSet<String> = BTreeSet::new();
    for raw in &req.watched_tickers {
        if let Ok(sym) = normalize_validated_ticker(raw) {
            watched_set.insert(sym);
            if watched_set.len() >= MAX_WATCHED_TICKERS {
                break;
            }
        }
    }
    let watched_tickers: Vec<String> = watched_set.iter().cloned().collect();

    // Build authorized ticker -> origin map.
    // Room-watched tickers take precedence so watching a ticker never leaks
    // whether it is also held in the owner's portfolio.
    let mut authorized_tickers: BTreeMap<String, CatalystTickerOrigin> = BTreeMap::new();
    for sym in &watched_tickers {
        authorized_tickers.insert(sym.clone(), CatalystTickerOrigin::RoomWatched);
    }
    if req.portfolio_grant_active {
        for raw in &req.portfolio_tickers {
            if let Ok(sym) = normalize_validated_ticker(raw) {
                authorized_tickers
                    .entry(sym)
                    .or_insert(CatalystTickerOrigin::PortfolioGranted);
            }
        }
    }

    let mut raw_items: Vec<CatalystEvent> = Vec::new();

    // 1. Official FOMC & BLS release schedules (PRD 12).
    raw_items.extend(catalysts_from_release_calendar(
        &req.release_events,
        req.now,
        horizon_end,
    ));

    // 2. Estimated SEC filing cadence windows for authorized tickers.
    for (ticker, origin) in &authorized_tickers {
        if let Some(est) = estimate_next_sec_filing_window(
            ticker,
            *origin,
            &req.sec_filing_history,
            req.now,
            horizon_end,
        )? {
            raw_items.push(est);
        }
    }

    // 3. Optional opt-in BYO calendar entries.
    for byo in &req.byo_entries {
        let Ok(validated) = validate_byo_entry(byo) else {
            continue;
        };
        if validated.scheduled_dt < req.now || validated.scheduled_dt > horizon_end {
            continue;
        }
        let (ticker, ticker_origin) = match validated.ticker {
            Some(sym) => {
                let Some(origin) = authorized_tickers.get(&sym).copied() else {
                    // Ticker is neither room-watched nor portfolio-granted: skip.
                    continue;
                };
                (Some(sym), origin)
            }
            None => (None, CatalystTickerOrigin::MacroPublic),
        };

        let date_compact = validated.scheduled_dt.format("%Y%m%d").to_string();
        let date_iso = validated.scheduled_dt.format("%Y-%m-%d").to_string();
        let title_slug = slugify_identifier_fragment(&validated.title, 24);
        let key_scope = ticker.as_deref().unwrap_or("room");
        let id_scope = ticker
            .as_deref()
            .map(|t| slugify_identifier_fragment(t, 12))
            .unwrap_or_else(|| title_slug.clone());

        let dedupe_key = format!(
            "{}:{key_scope}:{date_iso}:{title_slug}",
            validated.category.as_str()
        );
        let id_hash = short_hex_digest(&dedupe_key);

        let recommended_workflow = match validated.category {
            CatalystCategory::EarningsByo => Some(RecommendedWorkflow::Earnings),
            CatalystCategory::CustomByo => {
                if ticker.is_some() {
                    Some(RecommendedWorkflow::Brief)
                } else {
                    Some(RecommendedWorkflow::Macro)
                }
            }
            _ => None,
        };

        raw_items.push(CatalystEvent {
            catalyst_id: format!("cat_byo_{id_scope}_{date_compact}_{id_hash}"),
            dedupe_key,
            category: validated.category,
            title: validated.title,
            ticker,
            ticker_origin,
            scheduled_at: format_utc_rfc3339(validated.scheduled_dt),
            window_start_at: validated.window_start_dt.map(format_utc_rfc3339),
            window_end_at: validated.window_end_dt.map(format_utc_rfc3339),
            confidence: CatalystConfidence::UserSupplied,
            confidence_label: "User-supplied BYO calendar date".to_owned(),
            source_provider_id: "byo_calendar".to_owned(),
            license_class: LicenseClass::UserSupplied,
            attribution_text: validated.attribution_text,
            source_url: validated.source_url,
            filing_cadence_basis: None,
            recommended_workflow,
        });
    }

    // Deduplicate by dedupe_key, apply optional query filters, sort chronologically.
    let mut seen_dedupe: BTreeSet<String> = BTreeSet::new();
    let mut filtered: Vec<(DateTime<Utc>, CatalystEvent)> = Vec::new();

    for item in raw_items {
        if !seen_dedupe.insert(item.dedupe_key.clone()) {
            continue;
        }
        if let Some(cat_filter) = req.filter_category {
            if item.category != cat_filter {
                continue;
            }
        }
        if let Some(ref sym_filter) = filter_ticker {
            if item.ticker.as_deref() != Some(sym_filter.as_str()) {
                continue;
            }
        }
        let dt = parse_rfc3339_utc(&item.scheduled_at)?;
        filtered.push((dt, item));
    }

    filtered.sort_by(|(dt_a, a), (dt_b, b)| {
        (*dt_a, a.category, &a.ticker, &a.catalyst_id).cmp(&(
            *dt_b,
            b.category,
            &b.ticker,
            &b.catalyst_id,
        ))
    });
    filtered.truncate(MAX_CATALYST_ITEMS);

    let items: Vec<CatalystEvent> = filtered.into_iter().map(|(_, ev)| ev).collect();
    let total = items.len();

    Ok(CatalystFeed {
        room_id: req.room_id.clone(),
        mode: req.mode,
        generated_at: format_utc_rfc3339(req.now),
        horizon_days: req.horizon_days,
        portfolio_grant_active: req.portfolio_grant_active,
        watched_tickers,
        items,
        total,
        disclaimers: vec![
            DISCLAIMER_SEC_ESTIMATE.to_owned(),
            DISCLAIMER_PORTFOLIO_GRANT.to_owned(),
        ],
    })
}

fn short_hex_digest(input: &str) -> String {
    let digest = Sha256::digest(input.as_bytes());
    format!(
        "{:02x}{:02x}{:02x}{:02x}",
        digest[0], digest[1], digest[2], digest[3]
    )
}

fn slugify_identifier_fragment(raw: &str, max_len: usize) -> String {
    let mut out = String::new();
    let mut prev_underscore = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_underscore = false;
        } else if !prev_underscore && !out.is_empty() {
            out.push('_');
            prev_underscore = true;
        }
        if out.len() >= max_len {
            break;
        }
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() {
        "event".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Returns the deterministic official FOMC and BLS release schedule fixture
/// (public domain dates normalized to RFC3339 UTC via PRD-12's parser).
pub fn synthetic_official_release_calendar() -> Vec<ReleaseCalendarEvent> {
    const FIXTURE_JSON: &str = r#"{
        "events": [
            {"agency": "bls", "event_name": "BLS Consumer Price Index (CPI) Release", "date": "2027-01-13", "time": "08:30", "timezone": "ET"},
            {"agency": "fomc", "event_name": "Federal Reserve FOMC Policy Statement", "date": "2027-01-27", "time": "14:00", "timezone": "ET"},
            {"agency": "bls", "event_name": "BLS Employment Situation Summary", "date": "2027-02-05", "time": "08:30", "timezone": "ET"},
            {"agency": "bls", "event_name": "BLS Consumer Price Index (CPI) Release", "date": "2027-02-10", "time": "08:30", "timezone": "ET"},
            {"agency": "bls", "event_name": "BLS Employment Situation Summary", "date": "2027-03-05", "time": "08:30", "timezone": "ET"},
            {"agency": "bls", "event_name": "BLS Consumer Price Index (CPI) Release", "date": "2027-03-10", "time": "08:30", "timezone": "ET"},
            {"agency": "fomc", "event_name": "Federal Reserve FOMC Policy Statement", "date": "2027-03-17", "time": "14:00", "timezone": "ET"},
            {"agency": "fomc", "event_name": "Federal Reserve FOMC Policy Statement", "date": "2027-04-28", "time": "14:00", "timezone": "ET"},
            {"agency": "fomc", "event_name": "Federal Reserve FOMC Policy Statement", "date": "2027-06-16", "time": "14:00", "timezone": "ET"}
        ]
    }"#;
    parse_release_calendar_json(FIXTURE_JSON)
        .expect("embedded official release calendar fixture must be valid")
}

/// Returns deterministic historical SEC EDGAR 10-Q/10-K filing timestamps for
/// synthetic mode (zero external network calls).
pub fn synthetic_sec_filing_history() -> Vec<HistoricalSecFiling> {
    vec![
        // NVDA: 4 prior periodic filings with median 91-day cadence -> projects 2027-02-24T21:00:00Z (Form 10-K).
        HistoricalSecFiling {
            ticker: "NVDA".to_owned(),
            form_type: SecFormType::Form10K,
            filed_at_utc: "2026-02-25T21:00:00Z".to_owned(),
            source_url: Some("https://www.sec.gov/edgar/browse/?CIK=0001045810".to_owned()),
        },
        HistoricalSecFiling {
            ticker: "NVDA".to_owned(),
            form_type: SecFormType::Form10Q,
            filed_at_utc: "2026-05-27T21:00:00Z".to_owned(),
            source_url: Some("https://www.sec.gov/edgar/browse/?CIK=0001045810".to_owned()),
        },
        HistoricalSecFiling {
            ticker: "NVDA".to_owned(),
            form_type: SecFormType::Form10Q,
            filed_at_utc: "2026-08-26T21:00:00Z".to_owned(),
            source_url: Some("https://www.sec.gov/edgar/browse/?CIK=0001045810".to_owned()),
        },
        HistoricalSecFiling {
            ticker: "NVDA".to_owned(),
            form_type: SecFormType::Form10Q,
            filed_at_utc: "2026-11-25T21:00:00Z".to_owned(),
            source_url: Some("https://www.sec.gov/edgar/browse/?CIK=0001045810".to_owned()),
        },
        // AAPL: 4 prior periodic filings with median 91-day cadence -> projects 2027-01-29T21:00:00Z (Form 10-Q).
        HistoricalSecFiling {
            ticker: "AAPL".to_owned(),
            form_type: SecFormType::Form10Q,
            filed_at_utc: "2026-01-30T21:00:00Z".to_owned(),
            source_url: Some("https://www.sec.gov/edgar/browse/?CIK=0000320193".to_owned()),
        },
        HistoricalSecFiling {
            ticker: "AAPL".to_owned(),
            form_type: SecFormType::Form10Q,
            filed_at_utc: "2026-05-01T21:00:00Z".to_owned(),
            source_url: Some("https://www.sec.gov/edgar/browse/?CIK=0000320193".to_owned()),
        },
        HistoricalSecFiling {
            ticker: "AAPL".to_owned(),
            form_type: SecFormType::Form10Q,
            filed_at_utc: "2026-07-31T21:00:00Z".to_owned(),
            source_url: Some("https://www.sec.gov/edgar/browse/?CIK=0000320193".to_owned()),
        },
        HistoricalSecFiling {
            ticker: "AAPL".to_owned(),
            form_type: SecFormType::Form10K,
            filed_at_utc: "2026-10-30T21:00:00Z".to_owned(),
            source_url: Some("https://www.sec.gov/edgar/browse/?CIK=0000320193".to_owned()),
        },
        // MSFT: 4 prior periodic filings with median 91-day cadence -> projects 2027-01-27T21:00:00Z (Form 10-Q).
        HistoricalSecFiling {
            ticker: "MSFT".to_owned(),
            form_type: SecFormType::Form10Q,
            filed_at_utc: "2026-01-28T21:00:00Z".to_owned(),
            source_url: Some("https://www.sec.gov/edgar/browse/?CIK=0000789019".to_owned()),
        },
        HistoricalSecFiling {
            ticker: "MSFT".to_owned(),
            form_type: SecFormType::Form10Q,
            filed_at_utc: "2026-04-29T21:00:00Z".to_owned(),
            source_url: Some("https://www.sec.gov/edgar/browse/?CIK=0000789019".to_owned()),
        },
        HistoricalSecFiling {
            ticker: "MSFT".to_owned(),
            form_type: SecFormType::Form10K,
            filed_at_utc: "2026-07-29T21:00:00Z".to_owned(),
            source_url: Some("https://www.sec.gov/edgar/browse/?CIK=0000789019".to_owned()),
        },
        HistoricalSecFiling {
            ticker: "MSFT".to_owned(),
            form_type: SecFormType::Form10Q,
            filed_at_utc: "2026-10-28T21:00:00Z".to_owned(),
            source_url: Some("https://www.sec.gov/edgar/browse/?CIK=0000789019".to_owned()),
        },
        // AMD: 4 prior periodic filings with median 91-day cadence -> projects 2027-02-02T21:00:00Z (Form 10-K).
        HistoricalSecFiling {
            ticker: "AMD".to_owned(),
            form_type: SecFormType::Form10K,
            filed_at_utc: "2026-02-03T21:00:00Z".to_owned(),
            source_url: Some("https://www.sec.gov/edgar/browse/?CIK=0000002488".to_owned()),
        },
        HistoricalSecFiling {
            ticker: "AMD".to_owned(),
            form_type: SecFormType::Form10Q,
            filed_at_utc: "2026-05-05T21:00:00Z".to_owned(),
            source_url: Some("https://www.sec.gov/edgar/browse/?CIK=0000002488".to_owned()),
        },
        HistoricalSecFiling {
            ticker: "AMD".to_owned(),
            form_type: SecFormType::Form10Q,
            filed_at_utc: "2026-08-04T21:00:00Z".to_owned(),
            source_url: Some("https://www.sec.gov/edgar/browse/?CIK=0000002488".to_owned()),
        },
        HistoricalSecFiling {
            ticker: "AMD".to_owned(),
            form_type: SecFormType::Form10Q,
            filed_at_utc: "2026-11-03T21:00:00Z".to_owned(),
            source_url: Some("https://www.sec.gov/edgar/browse/?CIK=0000002488".to_owned()),
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_now() -> DateTime<Utc> {
        parse_rfc3339_utc(SYNTHETIC_CATALYSTS_NOW_RFC3339).expect("valid synthetic now")
    }

    #[test]
    fn sec_cadence_estimate_always_carries_estimated_from_filing_history_confidence() {
        let now = synthetic_now();
        let horizon_end = now + Duration::days(60);
        let history = synthetic_sec_filing_history();

        let event = estimate_next_sec_filing_window(
            "NVDA",
            CatalystTickerOrigin::RoomWatched,
            &history,
            now,
            horizon_end,
        )
        .expect("estimate succeeds")
        .expect("NVDA estimate falls inside 60d horizon");

        assert_eq!(event.category, CatalystCategory::SecFilingWindow);
        assert_eq!(
            event.confidence,
            CatalystConfidence::EstimatedFromFilingHistory
        );
        assert_eq!(event.confidence.as_str(), "estimated_from_filing_history");
        assert_eq!(event.ticker.as_deref(), Some("NVDA"));
        assert_eq!(event.ticker_origin, CatalystTickerOrigin::RoomWatched);
        assert_eq!(event.scheduled_at, "2027-02-24T21:00:00Z");
        assert_eq!(
            event.window_start_at.as_deref(),
            Some("2027-02-22T00:00:00Z")
        );
        assert_eq!(event.window_end_at.as_deref(), Some("2027-02-26T23:59:59Z"));
        assert!(
            event
                .filing_cadence_basis
                .as_deref()
                .unwrap_or_default()
                .contains("Median 91-day interval")
        );
        assert!(
            !event
                .confidence_label
                .to_ascii_lowercase()
                .contains("confirmed")
        );
    }

    #[test]
    fn portfolio_tickers_excluded_unless_grant_is_explicitly_active() {
        let now = synthetic_now();
        let base_req = CatalystFeedRequest {
            room_id: "room_night_wire".to_owned(),
            mode: CatalystFeedMode::Synthetic,
            now,
            horizon_days: 60,
            watched_tickers: vec!["NVDA".to_owned()],
            portfolio_grant_active: false,
            portfolio_tickers: vec!["AAPL".to_owned(), "MSFT".to_owned()],
            release_events: synthetic_official_release_calendar(),
            sec_filing_history: synthetic_sec_filing_history(),
            byo_entries: Vec::new(),
            filter_ticker: None,
            filter_category: None,
        };

        let denied_feed = build_catalyst_feed(&base_req).expect("feed without grant");
        assert!(!denied_feed.portfolio_grant_active);
        assert!(
            denied_feed
                .items
                .iter()
                .all(|item| item.ticker_origin != CatalystTickerOrigin::PortfolioGranted),
            "portfolio tickers must never appear when portfolio_grant_active is false"
        );
        assert!(
            denied_feed
                .items
                .iter()
                .all(|item| item.ticker.as_deref() != Some("AAPL")
                    && item.ticker.as_deref() != Some("MSFT"))
        );
        assert!(
            denied_feed
                .items
                .iter()
                .any(|item| item.ticker.as_deref() == Some("NVDA"))
        );

        let mut granted_req = base_req;
        granted_req.portfolio_grant_active = true;
        let granted_feed = build_catalyst_feed(&granted_req).expect("feed with grant");
        assert!(granted_feed.portfolio_grant_active);
        let aapl = granted_feed
            .items
            .iter()
            .find(|item| item.ticker.as_deref() == Some("AAPL"))
            .expect("AAPL included when portfolio grant active");
        assert_eq!(aapl.ticker_origin, CatalystTickerOrigin::PortfolioGranted);
        assert_eq!(
            aapl.confidence,
            CatalystConfidence::EstimatedFromFilingHistory
        );
    }

    #[test]
    fn byo_entries_normalize_timestamps_to_rfc3339_utc_and_respect_room_authorization() {
        let raw_byo = r#"{
            "events": [
                {
                    "title": "NVDA Investor Day (BYO)",
                    "ticker": "nvda",
                    "category": "custom_byo",
                    "scheduled_at_utc": "2027-01-20T14:00:00-05:00",
                    "source_url": "https://example.test/byo/nvda"
                },
                {
                    "title": "AAPL Earnings Call (BYO)",
                    "ticker": "AAPL",
                    "category": "earnings_byo",
                    "scheduled_at_utc": "2027-01-28T17:00:00-05:00"
                }
            ]
        }"#;
        let byo = parse_byo_calendar_json(raw_byo).expect("valid BYO JSON");
        assert_eq!(byo.len(), 2);

        let req = CatalystFeedRequest {
            room_id: "room_night_wire".to_owned(),
            mode: CatalystFeedMode::Synthetic,
            now: synthetic_now(),
            horizon_days: 60,
            watched_tickers: vec!["NVDA".to_owned()],
            portfolio_grant_active: false,
            portfolio_tickers: vec!["AAPL".to_owned()],
            release_events: Vec::new(),
            sec_filing_history: Vec::new(),
            byo_entries: byo,
            filter_ticker: None,
            filter_category: None,
        };
        let feed = build_catalyst_feed(&req).expect("feed");
        assert_eq!(feed.total, 1);
        assert_eq!(feed.items[0].ticker.as_deref(), Some("NVDA"));
        assert_eq!(feed.items[0].scheduled_at, "2027-01-20T19:00:00Z");
        assert_eq!(feed.items[0].confidence, CatalystConfidence::UserSupplied);
        assert_eq!(feed.items[0].license_class, LicenseClass::UserSupplied);
    }

    #[test]
    fn all_emitted_timestamps_are_strict_rfc3339_utc_and_sorted() {
        let req = CatalystFeedRequest {
            room_id: "room_night_wire".to_owned(),
            mode: CatalystFeedMode::Synthetic,
            now: synthetic_now(),
            horizon_days: 90,
            watched_tickers: vec!["NVDA".to_owned(), "AMD".to_owned()],
            portfolio_grant_active: true,
            portfolio_tickers: vec!["AAPL".to_owned()],
            release_events: synthetic_official_release_calendar(),
            sec_filing_history: synthetic_sec_filing_history(),
            byo_entries: Vec::new(),
            filter_ticker: None,
            filter_category: None,
        };
        let feed = build_catalyst_feed(&req).expect("feed");
        assert!(feed.generated_at.ends_with('Z'));
        assert_eq!(feed.total, feed.items.len());
        assert!(feed.total >= 6);

        let mut prev: Option<DateTime<Utc>> = None;
        for item in &feed.items {
            assert!(
                item.scheduled_at.ends_with('Z'),
                "scheduled_at must end with Z: {}",
                item.scheduled_at
            );
            let dt = parse_rfc3339_utc(&item.scheduled_at).expect("valid UTC");
            if let Some(p) = prev {
                assert!(dt >= p, "items must be sorted chronologically");
            }
            prev = Some(dt);
            if let Some(ref start) = item.window_start_at {
                assert!(start.ends_with('Z'));
                parse_rfc3339_utc(start).expect("valid window_start_at");
            }
            if let Some(ref end) = item.window_end_at {
                assert!(end.ends_with('Z'));
                parse_rfc3339_utc(end).expect("valid window_end_at");
            }
        }
    }

    #[test]
    fn rejects_invalid_horizon_and_duplicate_byo_keys() {
        let req = CatalystFeedRequest {
            room_id: "room_night_wire".to_owned(),
            mode: CatalystFeedMode::Synthetic,
            now: synthetic_now(),
            horizon_days: 0,
            watched_tickers: Vec::new(),
            portfolio_grant_active: false,
            portfolio_tickers: Vec::new(),
            release_events: Vec::new(),
            sec_filing_history: Vec::new(),
            byo_entries: Vec::new(),
            filter_ticker: None,
            filter_category: None,
        };
        assert!(matches!(
            build_catalyst_feed(&req),
            Err(CatalystError::InvalidHorizon(0))
        ));

        let dup_json = r#"{"events": [], "events": []}"#;
        assert!(matches!(
            parse_byo_calendar_json(dup_json),
            Err(CatalystError::InvalidByoCalendar(_))
        ));
    }

    #[test]
    fn distinct_byo_events_for_same_ticker_and_date_have_unique_catalyst_ids() {
        let raw_byo = r#"{
            "events": [
                {
                    "title": "NVDA Q4 Earnings Release (BYO)",
                    "ticker": "NVDA",
                    "category": "earnings_byo",
                    "scheduled_at_utc": "2027-01-20T21:00:00Z"
                },
                {
                    "title": "NVDA Investor Call (BYO)",
                    "ticker": "NVDA",
                    "category": "custom_byo",
                    "scheduled_at_utc": "2027-01-20T22:00:00Z"
                }
            ]
        }"#;
        let byo = parse_byo_calendar_json(raw_byo).expect("valid BYO JSON");
        let req = CatalystFeedRequest {
            room_id: "room_night_wire".to_owned(),
            mode: CatalystFeedMode::Synthetic,
            now: synthetic_now(),
            horizon_days: 60,
            watched_tickers: vec!["NVDA".to_owned()],
            portfolio_grant_active: false,
            portfolio_tickers: Vec::new(),
            release_events: Vec::new(),
            sec_filing_history: Vec::new(),
            byo_entries: byo,
            filter_ticker: None,
            filter_category: None,
        };
        let feed = build_catalyst_feed(&req).expect("feed");
        assert_eq!(feed.total, 2);
        assert_ne!(feed.items[0].catalyst_id, feed.items[1].catalyst_id);
        assert_ne!(feed.items[0].dedupe_key, feed.items[1].dedupe_key);
    }
}
