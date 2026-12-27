//! Explicit, deterministic ISO 4217 FX rate resolution for mixed-currency
//! portfolio normalization (PRD-09 D004 / T908).
//!
//! Guarantees:
//! - Explicit [`FxRateProvider`] trait with deterministic synthetic table
//!   ([`StaticSyntheticFxProvider`]) and read-only FRED H.10 FX series resolver
//!   ([`FredFxRateProvider`]).
//! - Supports major ISO 4217 currencies (`USD`, `EUR`, `GBP`, `JPY`, `CAD`,
//!   `CHF`, `AUD`) with deterministic cross-rates via `USD` and explicit
//!   `YYYY-MM-DD` observation dates.
//! - Fails closed with [`FxError::UnsupportedCurrency`] (HTTP `400`) or
//!   [`FxError::RateUnavailable`] (HTTP `503`) whenever a currency is
//!   unsupported or a required live FX rate is missing/unavailable — never
//!   fabricating or substituting a `1.0` multiplier.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::http_client::{BoundedHttpClient, ReadOnlyRequest};
use crate::portfolio_ingest::reject_duplicate_json_keys;

/// Major ISO 4217 currencies supported for deterministic FX normalization.
pub const SUPPORTED_FX_CURRENCIES: &[&str] = &["USD", "EUR", "GBP", "JPY", "CAD", "CHF", "AUD"];

/// Default FRED observations endpoint path for read-only FX series fetches.
pub const DEFAULT_FRED_FX_OBSERVATIONS_PATH: &str = "/fred/series/observations";

/// Default observation date (`YYYY-MM-DD`) stamped by [`StaticSyntheticFxProvider::default`].
pub const DEFAULT_SYNTHETIC_FX_AS_OF: &str = "2026-12-20";

/// Quoting convention for a Federal Reserve H.10 FRED FX series relative to `USD`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FredFxQuoteConvention {
    /// FRED reports U.S. Dollars per 1 unit of foreign currency (`DEXUSEU`, `DEXUSUK`, `DEXUSAL`).
    UsdPerForeign,
    /// FRED reports foreign currency units per 1 U.S. Dollar (`DEXJPUS`, `DEXCAUS`, `DEXSZUS`).
    ForeignPerUsd,
}

/// Canonical mapping from a supported non-USD currency to its read-only FRED FX series.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FredFxSeriesSpec {
    pub currency: &'static str,
    pub series_id: &'static str,
    pub convention: FredFxQuoteConvention,
}

/// Official Federal Reserve H.10 FX series supported by [`FredFxRateProvider`].
pub const FRED_FX_SERIES: &[FredFxSeriesSpec] = &[
    FredFxSeriesSpec {
        currency: "EUR",
        series_id: "DEXUSEU",
        convention: FredFxQuoteConvention::UsdPerForeign,
    },
    FredFxSeriesSpec {
        currency: "GBP",
        series_id: "DEXUSUK",
        convention: FredFxQuoteConvention::UsdPerForeign,
    },
    FredFxSeriesSpec {
        currency: "JPY",
        series_id: "DEXJPUS",
        convention: FredFxQuoteConvention::ForeignPerUsd,
    },
    FredFxSeriesSpec {
        currency: "CAD",
        series_id: "DEXCAUS",
        convention: FredFxQuoteConvention::ForeignPerUsd,
    },
    FredFxSeriesSpec {
        currency: "CHF",
        series_id: "DEXSZUS",
        convention: FredFxQuoteConvention::ForeignPerUsd,
    },
    FredFxSeriesSpec {
        currency: "AUD",
        series_id: "DEXUSAL",
        convention: FredFxQuoteConvention::UsdPerForeign,
    },
];

/// Returns the FRED H.10 series specification for a supported non-USD ISO 4217 currency.
pub fn fred_fx_series_for_currency(currency: &str) -> Option<FredFxSeriesSpec> {
    let upper = currency.trim().to_ascii_uppercase();
    FRED_FX_SERIES
        .iter()
        .copied()
        .find(|spec| spec.currency == upper)
}

/// Returns `true` if `currency` is in [`SUPPORTED_FX_CURRENCIES`].
pub fn is_supported_fx_currency(currency: &str) -> bool {
    let trimmed = currency.trim();
    if trimmed.len() != 3 || !trimmed.chars().all(|c| c.is_ascii_alphabetic()) {
        return false;
    }
    let upper = trimmed.to_ascii_uppercase();
    SUPPORTED_FX_CURRENCIES.contains(&upper.as_str())
}

/// Fail-closed FX resolution errors.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum FxError {
    /// Requested ISO 4217 currency is invalid or unsupported (HTTP `400`).
    #[error("unsupported ISO 4217 currency for FX normalization: {currency}")]
    UnsupportedCurrency { currency: String },

    /// Supplied `as_of` date or timestamp is malformed (HTTP `400`).
    #[error("invalid FX as_of date {as_of:?}: expected YYYY-MM-DD or RFC 3339 timestamp")]
    InvalidAsOf { as_of: String },

    /// Required live FX observation is missing, invalid, or upstream is unavailable (HTTP `503`).
    #[error("FX rate unavailable for {from_currency}->{to_currency}: {reason}")]
    RateUnavailable {
        from_currency: String,
        to_currency: String,
        reason: String,
    },
}

impl FxError {
    /// Canonical HTTP status code per PRD-09 D004:
    /// - `UnsupportedCurrency` / `InvalidAsOf` -> `400`
    /// - `RateUnavailable` -> `503`
    pub const fn http_status(&self) -> u16 {
        match self {
            Self::UnsupportedCurrency { .. } | Self::InvalidAsOf { .. } => 400,
            Self::RateUnavailable { .. } => 503,
        }
    }

    /// Stable machine-readable diagnostic error code.
    pub const fn error_code(&self) -> &'static str {
        match self {
            Self::UnsupportedCurrency { .. } => "unsupported_currency",
            Self::InvalidAsOf { .. } => "invalid_as_of",
            Self::RateUnavailable { .. } => "fx_rate_unavailable",
        }
    }
}

/// Resolved deterministic FX quote (`1 unit of from_currency = rate units of to_currency`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FxQuote {
    pub from_currency: String,
    pub to_currency: String,
    /// Strictly positive finite conversion multiplier applied to convert
    /// `from_currency` into `to_currency`.
    pub rate: f64,
    /// Observation date (`YYYY-MM-DD`) of the FX rate applied.
    pub as_of: String,
    /// Provenance source identifier (e.g. `"synthetic_fx_table"` or `"fred:DEXUSEU"`).
    pub source: String,
}

/// Explicit, deterministic FX rate provider seam.
///
/// Implementations must fail closed with [`FxError::UnsupportedCurrency`] or
/// [`FxError::RateUnavailable`] and must never substitute a `1.0` multiplier
/// when a currency is unsupported or a live FX rate is unavailable.
pub trait FxRateProvider: Send + Sync {
    /// Resolves the conversion rate from `from_currency` into `to_currency`
    /// on or before an optional `as_of` (`YYYY-MM-DD` or RFC 3339 timestamp).
    fn rate(
        &self,
        from_currency: &str,
        to_currency: &str,
        as_of: Option<&str>,
    ) -> Result<FxQuote, FxError>;
}

/// Normalizes and validates a currency code against [`SUPPORTED_FX_CURRENCIES`].
fn normalize_supported_currency(raw: &str) -> Result<String, FxError> {
    let trimmed = raw.trim();
    let upper = trimmed.to_ascii_uppercase();
    if trimmed.len() == 3
        && trimmed.chars().all(|c| c.is_ascii_alphabetic())
        && SUPPORTED_FX_CURRENCIES.contains(&upper.as_str())
    {
        Ok(upper)
    } else {
        Err(FxError::UnsupportedCurrency {
            currency: if upper.is_empty() {
                raw.to_string()
            } else {
                upper
            },
        })
    }
}

/// Parses an optional `YYYY-MM-DD` or RFC 3339 `as_of` string into a `NaiveDate`,
/// failing closed with [`FxError::InvalidAsOf`] (HTTP `400`) on any malformed input.
fn parse_optional_as_of_date(raw: Option<&str>) -> Result<Option<NaiveDate>, FxError> {
    let Some(raw_str) = raw else {
        return Ok(None);
    };
    let trimmed = raw_str.trim();
    if trimmed.is_empty() {
        return Err(FxError::InvalidAsOf {
            as_of: raw_str.to_string(),
        });
    }
    if let Ok(date) = NaiveDate::parse_from_str(trimmed, "%Y-%m-%d") {
        return Ok(Some(date));
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Ok(Some(dt.date_naive()));
    }
    Err(FxError::InvalidAsOf {
        as_of: raw_str.to_string(),
    })
}

/// Internal deterministic quote entry relative to `USD` for [`StaticSyntheticFxProvider`].
#[derive(Debug, Clone, Copy, PartialEq)]
struct SyntheticUsdLeg {
    value: f64,
    convention: FredFxQuoteConvention,
}

impl SyntheticUsdLeg {
    fn usd_per_unit(self) -> f64 {
        match self.convention {
            FredFxQuoteConvention::UsdPerForeign => self.value,
            FredFxQuoteConvention::ForeignPerUsd => 1.0 / self.value,
        }
    }
}

/// Deterministic synthetic FX rate table supporting `USD`, `EUR`, `GBP`, `JPY`,
/// `CAD`, `CHF`, and `AUD` with cross-rates computed via `USD` and explicit
/// `YYYY-MM-DD` observation dates.
#[derive(Debug, Clone)]
pub struct StaticSyntheticFxProvider {
    as_of: NaiveDate,
    legs: BTreeMap<String, SyntheticUsdLeg>,
}

impl Default for StaticSyntheticFxProvider {
    fn default() -> Self {
        let default_date = NaiveDate::parse_from_str(DEFAULT_SYNTHETIC_FX_AS_OF, "%Y-%m-%d")
            .expect("valid default synthetic FX date");
        Self::with_as_of(default_date)
    }
}

impl StaticSyntheticFxProvider {
    /// Creates the canonical deterministic synthetic FX table stamped with `as_of`.
    ///
    /// Canonical USD-anchored table:
    /// - `USD`: `1.0`
    /// - `EUR`: `1.08` USD per 1 EUR
    /// - `GBP`: `1.27` USD per 1 GBP
    /// - `JPY`: `155.0` JPY per 1 USD (`1 JPY = 1 / 155 USD`)
    /// - `CAD`: `1.38` CAD per 1 USD (`1 CAD = 1 / 1.38 USD`)
    /// - `CHF`: `0.88` CHF per 1 USD (`1 CHF = 1 / 0.88 USD`)
    /// - `AUD`: `0.65` USD per 1 AUD
    pub fn with_as_of(as_of: NaiveDate) -> Self {
        let mut legs = BTreeMap::new();
        legs.insert(
            "USD".to_string(),
            SyntheticUsdLeg {
                value: 1.0,
                convention: FredFxQuoteConvention::UsdPerForeign,
            },
        );
        legs.insert(
            "EUR".to_string(),
            SyntheticUsdLeg {
                value: 1.08,
                convention: FredFxQuoteConvention::UsdPerForeign,
            },
        );
        legs.insert(
            "GBP".to_string(),
            SyntheticUsdLeg {
                value: 1.27,
                convention: FredFxQuoteConvention::UsdPerForeign,
            },
        );
        legs.insert(
            "JPY".to_string(),
            SyntheticUsdLeg {
                value: 155.0,
                convention: FredFxQuoteConvention::ForeignPerUsd,
            },
        );
        legs.insert(
            "CAD".to_string(),
            SyntheticUsdLeg {
                value: 1.38,
                convention: FredFxQuoteConvention::ForeignPerUsd,
            },
        );
        legs.insert(
            "CHF".to_string(),
            SyntheticUsdLeg {
                value: 0.88,
                convention: FredFxQuoteConvention::ForeignPerUsd,
            },
        );
        legs.insert(
            "AUD".to_string(),
            SyntheticUsdLeg {
                value: 0.65,
                convention: FredFxQuoteConvention::UsdPerForeign,
            },
        );
        Self { as_of, legs }
    }

    /// Creates a custom deterministic table from explicit `USD per 1 unit` rates.
    ///
    /// Rejects non-finite, non-positive, or unsupported currency codes.
    pub fn from_usd_rates(
        as_of: NaiveDate,
        usd_per_unit: BTreeMap<String, f64>,
    ) -> Result<Self, FxError> {
        let mut legs = BTreeMap::new();
        legs.insert(
            "USD".to_string(),
            SyntheticUsdLeg {
                value: 1.0,
                convention: FredFxQuoteConvention::UsdPerForeign,
            },
        );
        for (raw_ccy, rate) in usd_per_unit {
            let ccy = normalize_supported_currency(&raw_ccy)?;
            if !rate.is_finite() || rate <= 0.0 {
                return Err(FxError::RateUnavailable {
                    from_currency: ccy,
                    to_currency: "USD".to_string(),
                    reason: "configured synthetic FX rate must be finite and strictly positive"
                        .to_string(),
                });
            }
            legs.insert(
                ccy,
                SyntheticUsdLeg {
                    value: rate,
                    convention: FredFxQuoteConvention::UsdPerForeign,
                },
            );
        }
        Ok(Self { as_of, legs })
    }

    /// Returns the explicit `YYYY-MM-DD` observation date stamped by this provider.
    pub fn as_of_date(&self) -> NaiveDate {
        self.as_of
    }
}

impl FxRateProvider for StaticSyntheticFxProvider {
    fn rate(
        &self,
        from_currency: &str,
        to_currency: &str,
        as_of: Option<&str>,
    ) -> Result<FxQuote, FxError> {
        let from = normalize_supported_currency(from_currency)?;
        let to = normalize_supported_currency(to_currency)?;
        let _ = parse_optional_as_of_date(as_of)?;
        let as_of_str = self.as_of.format("%Y-%m-%d").to_string();

        if from == to {
            return Ok(FxQuote {
                from_currency: from,
                to_currency: to,
                rate: 1.0,
                as_of: as_of_str,
                source: "synthetic_fx_table".to_string(),
            });
        }

        let from_leg = self
            .legs
            .get(&from)
            .ok_or_else(|| FxError::RateUnavailable {
                from_currency: from.clone(),
                to_currency: to.clone(),
                reason: format!("no synthetic FX rate configured for {from}"),
            })?;
        let to_leg = self.legs.get(&to).ok_or_else(|| FxError::RateUnavailable {
            from_currency: from.clone(),
            to_currency: to.clone(),
            reason: format!("no synthetic FX rate configured for {to}"),
        })?;

        let rate = compute_cross_rate(*from_leg, *to_leg, &from, &to)?;
        Ok(FxQuote {
            from_currency: from,
            to_currency: to,
            rate,
            as_of: as_of_str,
            source: "synthetic_fx_table".to_string(),
        })
    }
}

/// Computes `1 unit of from -> to` with minimal floating-point rounding when one
/// leg is `USD` and the other leg is quoted `ForeignPerUsd` or `UsdPerForeign`.
fn compute_cross_rate(
    from_leg: SyntheticUsdLeg,
    to_leg: SyntheticUsdLeg,
    from: &str,
    to: &str,
) -> Result<f64, FxError> {
    let rate = if from == "USD" {
        match to_leg.convention {
            FredFxQuoteConvention::ForeignPerUsd => to_leg.value,
            FredFxQuoteConvention::UsdPerForeign => 1.0 / to_leg.value,
        }
    } else if to == "USD" {
        from_leg.usd_per_unit()
    } else {
        from_leg.usd_per_unit() / to_leg.usd_per_unit()
    };

    if !rate.is_finite() || rate <= 0.0 {
        return Err(FxError::RateUnavailable {
            from_currency: from.to_string(),
            to_currency: to.to_string(),
            reason: "computed FX rate is not finite and strictly positive".to_string(),
        });
    }
    Ok(rate)
}

/// Read-only transport seam for fetching raw St. Louis Fed FRED FX series JSON.
///
/// Unit tests inject [`InMemoryFredFixtureFetcher`] with zero live network calls.
pub trait FredSeriesFetcher: Send + Sync {
    /// Returns the raw JSON payload for `series_id` (e.g. `"DEXUSEU"`), or an
    /// error message when the series is missing or upstream is unavailable.
    fn fetch_series_json(&self, series_id: &str) -> Result<String, String>;
}

/// In-memory fixture fetcher for deterministic offline unit tests and prefetched
/// live FRED FX payloads.
#[derive(Debug, Clone, Default)]
pub struct InMemoryFredFixtureFetcher {
    responses: BTreeMap<String, Result<String, String>>,
}

impl InMemoryFredFixtureFetcher {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a raw JSON fixture payload for `series_id` (case-normalized to uppercase).
    pub fn with_series(mut self, series_id: impl Into<String>, json: impl Into<String>) -> Self {
        let key = series_id.into().trim().to_ascii_uppercase();
        self.responses.insert(key, Ok(json.into()));
        self
    }

    /// Registers an explicit unavailable error for `series_id` (simulating HTTP 503/timeout).
    pub fn with_unavailable(
        mut self,
        series_id: impl Into<String>,
        reason: impl Into<String>,
    ) -> Self {
        let key = series_id.into().trim().to_ascii_uppercase();
        self.responses.insert(key, Err(reason.into()));
        self
    }
}

impl FredSeriesFetcher for InMemoryFredFixtureFetcher {
    fn fetch_series_json(&self, series_id: &str) -> Result<String, String> {
        let key = series_id.trim().to_ascii_uppercase();
        match self.responses.get(&key) {
            Some(Ok(json)) => Ok(json.clone()),
            Some(Err(reason)) => Err(reason.clone()),
            None => Err(format!("FRED FX series {key} is unavailable")),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawFredFxValue {
    Number(f64),
    Text(String),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFredFxObservation {
    date: String,
    value: RawFredFxValue,
    #[serde(default)]
    #[allow(dead_code)]
    realtime_start: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    realtime_end: Option<String>,
}

/// Closed-schema FRED FX observations payload accepting both full St. Louis Fed
/// API responses and compact fixture payloads while rejecting unknown fields.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFredFxPayload {
    #[serde(default)]
    series_id: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    realtime_start: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    realtime_end: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    observation_start: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    observation_end: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    units: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    output_type: Option<u32>,
    #[serde(default)]
    #[allow(dead_code)]
    file_type: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    order_by: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    sort_order: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    count: Option<u64>,
    #[serde(default)]
    #[allow(dead_code)]
    offset: Option<u64>,
    #[serde(default)]
    #[allow(dead_code)]
    limit: Option<u64>,
    #[serde(default)]
    #[allow(dead_code)]
    frequency: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    observation_time: Option<String>,
    observations: Vec<RawFredFxObservation>,
}

/// Strictly parses a FRED FX series JSON payload, skipping `"."` bank-holiday
/// observations, and returns the latest valid `(NaiveDate, f64)` observation on
/// or before optional `as_of`.
pub fn parse_fred_fx_observations_json(
    raw_json: &str,
    expected_series_id: &str,
    as_of: Option<NaiveDate>,
) -> Result<(NaiveDate, f64), String> {
    reject_duplicate_json_keys(raw_json)
        .map_err(|err| format!("FRED FX payload rejected: {err}"))?;

    let payload: RawFredFxPayload = serde_json::from_str(raw_json)
        .map_err(|err| format!("malformed FRED FX JSON payload for {expected_series_id}: {err}"))?;

    let expected_upper = expected_series_id.trim().to_ascii_uppercase();
    if let Some(ref found_id) = payload.series_id {
        let found_upper = found_id.trim().to_ascii_uppercase();
        if found_upper != expected_upper {
            return Err(format!(
                "FRED FX response series_id mismatch: expected {expected_upper}, got {found_upper}"
            ));
        }
    }

    let mut best: Option<(NaiveDate, f64)> = None;
    for obs in payload.observations {
        let obs_date = NaiveDate::parse_from_str(obs.date.trim(), "%Y-%m-%d").map_err(|_| {
            format!(
                "invalid FRED FX observation date {:?} in {expected_upper}",
                obs.date
            )
        })?;

        let parsed_val = match obs.value {
            RawFredFxValue::Number(v) => Some(v),
            RawFredFxValue::Text(ref text) => {
                let trimmed = text.trim();
                // Real St. Louis Fed FRED H.10 series emit "." on market/bank holidays.
                if trimmed == "." {
                    None
                } else {
                    let parsed: f64 = trimmed.parse().map_err(|_| {
                        format!(
                            "unparseable FRED FX observation value {trimmed:?} in {expected_upper}"
                        )
                    })?;
                    Some(parsed)
                }
            }
        };

        let Some(rate_val) = parsed_val else {
            continue;
        };
        if !rate_val.is_finite() || rate_val <= 0.0 {
            return Err(format!(
                "non-positive or non-finite FRED FX value {rate_val} on {obs_date} in {expected_upper}"
            ));
        }

        if let Some(limit_date) = as_of {
            if obs_date > limit_date {
                continue;
            }
        }

        match best {
            None => best = Some((obs_date, rate_val)),
            Some((best_date, _)) if obs_date >= best_date => best = Some((obs_date, rate_val)),
            Some(_) => {}
        }
    }

    best.ok_or_else(|| match as_of {
        Some(limit) => {
            format!("FRED FX series {expected_upper} has no valid observation on or before {limit}")
        }
        None => format!("FRED FX series {expected_upper} has no valid observations"),
    })
}

/// Read-only FRED H.10 FX series rate resolver (`DEXUSEU`, `DEXUSUK`, `DEXJPUS`,
/// `DEXCAUS`, `DEXSZUS`, `DEXUSAL`).
///
/// Fails closed with [`FxError::UnsupportedCurrency`] (HTTP `400`) for
/// unsupported currencies and [`FxError::RateUnavailable`] (HTTP `503`) whenever
/// any required series is missing, unreachable, malformed, or lacks a valid
/// observation — never substituting `1.0`.
#[derive(Debug, Clone)]
pub struct FredFxRateProvider<F: FredSeriesFetcher> {
    fetcher: F,
}

impl<F: FredSeriesFetcher> FredFxRateProvider<F> {
    /// Creates a FRED FX rate provider backed by `fetcher`.
    pub fn new(fetcher: F) -> Self {
        Self { fetcher }
    }

    fn resolve_usd_leg(
        &self,
        currency: &str,
        from_ctx: &str,
        to_ctx: &str,
        as_of: Option<NaiveDate>,
    ) -> Result<(SyntheticUsdLeg, NaiveDate, &'static str), FxError> {
        let spec =
            fred_fx_series_for_currency(currency).ok_or_else(|| FxError::UnsupportedCurrency {
                currency: currency.to_string(),
            })?;

        let raw_json = self
            .fetcher
            .fetch_series_json(spec.series_id)
            .map_err(|reason| FxError::RateUnavailable {
                from_currency: from_ctx.to_string(),
                to_currency: to_ctx.to_string(),
                reason,
            })?;

        let (obs_date, obs_value) =
            parse_fred_fx_observations_json(&raw_json, spec.series_id, as_of).map_err(
                |reason| FxError::RateUnavailable {
                    from_currency: from_ctx.to_string(),
                    to_currency: to_ctx.to_string(),
                    reason,
                },
            )?;

        Ok((
            SyntheticUsdLeg {
                value: obs_value,
                convention: spec.convention,
            },
            obs_date,
            spec.series_id,
        ))
    }
}

impl FredFxRateProvider<InMemoryFredFixtureFetcher> {
    /// Constructs a FRED FX provider directly from an in-memory fixture fetcher
    /// (zero live network calls).
    pub fn from_fixtures(fixtures: InMemoryFredFixtureFetcher) -> Self {
        Self::new(fixtures)
    }

    /// Prefetches the required read-only FRED FX series over [`BoundedHttpClient`]
    /// for the supplied ISO 4217 currencies and optional historical `as_of` cutoff
    /// (`observation_end=YYYY-MM-DD`), returning an immutable [`FredFxRateProvider`]
    /// for deterministic synchronous ingestion.
    ///
    /// Strictly uses HTTP `GET` and never fabricates missing rates: HTTP/network
    /// errors are recorded per series so requesting that currency fails closed
    /// with [`FxError::RateUnavailable`] (HTTP `503`). Malformed `as_of` inputs
    /// fail closed upfront with [`FxError::InvalidAsOf`] (HTTP `400`).
    pub async fn prefetch_from_http(
        http: &BoundedHttpClient,
        base_url: &str,
        observations_path: &str,
        api_key: Option<&str>,
        currencies: &[&str],
        as_of: Option<&str>,
    ) -> Result<Self, FxError> {
        let observation_end = parse_optional_as_of_date(as_of)?;

        let mut required_series = BTreeSet::new();
        for raw in currencies {
            let ccy = normalize_supported_currency(raw)?;
            if ccy == "USD" {
                continue;
            }
            if let Some(spec) = fred_fx_series_for_currency(&ccy) {
                required_series.insert(spec.series_id);
            }
        }

        let trimmed_base = base_url.trim().trim_end_matches('/');
        let trimmed_path = if observations_path.starts_with('/') {
            observations_path.to_string()
        } else {
            format!("/{observations_path}")
        };
        let endpoint_url = format!("{trimmed_base}{trimmed_path}");

        let mut fixtures = InMemoryFredFixtureFetcher::new();
        for series_id in required_series {
            let mut request = ReadOnlyRequest::get(&endpoint_url)
                .with_query_param("series_id", series_id)
                .with_query_param("file_type", "json")
                .with_query_param("sort_order", "desc")
                .with_query_param("limit", "10");
            if let Some(end_date) = observation_end {
                request = request
                    .with_query_param("observation_end", end_date.format("%Y-%m-%d").to_string());
            }
            if let Some(key) = api_key {
                let trimmed_key = key.trim();
                if !trimmed_key.is_empty() {
                    request = request.with_query_param("api_key", trimmed_key);
                }
            }

            match http.execute(&request).await {
                Ok(resp) => {
                    fixtures = fixtures.with_series(series_id, resp.body);
                }
                Err(err) => {
                    fixtures = fixtures.with_unavailable(
                        series_id,
                        format!("FRED FX request failed ({})", err.diagnostic_code()),
                    );
                }
            }
        }

        Ok(Self::from_fixtures(fixtures))
    }
}

impl<F: FredSeriesFetcher> FxRateProvider for FredFxRateProvider<F> {
    fn rate(
        &self,
        from_currency: &str,
        to_currency: &str,
        as_of: Option<&str>,
    ) -> Result<FxQuote, FxError> {
        let from = normalize_supported_currency(from_currency)?;
        let to = normalize_supported_currency(to_currency)?;
        let requested_date = parse_optional_as_of_date(as_of)?;

        if from == to {
            let resolved_date = requested_date
                .unwrap_or_else(|| DateTime::<Utc>::from(std::time::SystemTime::now()).date_naive())
                .format("%Y-%m-%d")
                .to_string();
            return Ok(FxQuote {
                from_currency: from,
                to_currency: to,
                rate: 1.0,
                as_of: resolved_date,
                source: "fred:identity".to_string(),
            });
        }

        if from == "USD" {
            let (to_leg, obs_date, series_id) =
                self.resolve_usd_leg(&to, &from, &to, requested_date)?;
            let usd_leg = SyntheticUsdLeg {
                value: 1.0,
                convention: FredFxQuoteConvention::UsdPerForeign,
            };
            let rate = compute_cross_rate(usd_leg, to_leg, &from, &to)?;
            return Ok(FxQuote {
                from_currency: from,
                to_currency: to,
                rate,
                as_of: obs_date.format("%Y-%m-%d").to_string(),
                source: format!("fred:{series_id}"),
            });
        }

        if to == "USD" {
            let (from_leg, obs_date, series_id) =
                self.resolve_usd_leg(&from, &from, &to, requested_date)?;
            let usd_leg = SyntheticUsdLeg {
                value: 1.0,
                convention: FredFxQuoteConvention::UsdPerForeign,
            };
            let rate = compute_cross_rate(from_leg, usd_leg, &from, &to)?;
            return Ok(FxQuote {
                from_currency: from,
                to_currency: to,
                rate,
                as_of: obs_date.format("%Y-%m-%d").to_string(),
                source: format!("fred:{series_id}"),
            });
        }

        let (from_leg, from_date, from_series) =
            self.resolve_usd_leg(&from, &from, &to, requested_date)?;
        let (to_leg, to_date, to_series) = self.resolve_usd_leg(&to, &from, &to, requested_date)?;
        let rate = compute_cross_rate(from_leg, to_leg, &from, &to)?;
        // Conservative freshness: cross-rate observation date is the older of the two legs.
        let effective_date = from_date.min(to_date);
        Ok(FxQuote {
            from_currency: from,
            to_currency: to,
            rate,
            as_of: effective_date.format("%Y-%m-%d").to_string(),
            source: format!("fred:{from_series}/{to_series}"),
        })
    }
}
