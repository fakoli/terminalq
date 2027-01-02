//! Native pure-Rust Frankfurter ECB reference FX adapter (latest and historical
//! ranges) with two-tier local archival caching (PRD-12 R005 / D001 / D003).
//!
//! Every emitted FX observation carries the verbatim attribution:
//! `"reference rate — not a tradable quote"`. Past business days are stored
//! immutably so cached historical lookups make zero outbound HTTP calls.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::time::Duration;

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::adapters::VALID_ISO_CURRENCIES;
use crate::archival_cache::{
    ArchivalCache, ArchivalCacheError, ArchivalLookup, CacheTier, PutOptions,
};
use crate::http_client::{BoundedHttpClient, HttpTransportError, ReadOnlyRequest};
use crate::portfolio_ingest::reject_duplicate_json_keys;

/// Canonical public Frankfurter ECB API base URL.
pub const FRANKFURTER_BASE_URL: &str = "https://api.frankfurter.app";
/// Required verbatim attribution for every emitted Frankfurter FX observation.
pub const FRANKFURTER_ATTRIBUTION_TEXT: &str = "reference rate — not a tradable quote";
pub const FRANKFURTER_LICENSE_CLASS: &str = "open_reference";
/// Hard byte cap for Frankfurter JSON responses (4 MiB).
pub const MAX_FRANKFURTER_JSON_BYTES: usize = 4 * 1024 * 1024;
/// Default volatile TTL for latest FX rate checks (4 hours).
pub const DEFAULT_FRANKFURTER_VOLATILE_TTL: Duration = Duration::from_secs(4 * 3600);

/// Errors emitted by the Frankfurter ECB reference FX adapter.
#[derive(Debug, Error)]
pub enum FrankfurterFxError {
    #[error("malformed Frankfurter FX payload: {reason}")]
    MalformedPayload { reason: String },
    #[error("invalid currency code '{code}'")]
    InvalidCurrency { code: String },
    #[error("invalid date '{raw}': must be YYYY-MM-DD")]
    InvalidDate { raw: String },
    #[error("invalid FX request: {0}")]
    InvalidRequest(String),
    #[error("HTTP transport error fetching Frankfurter FX: {0}")]
    Http(#[from] HttpTransportError),
    #[error("archival cache error: {0}")]
    Cache(#[from] ArchivalCacheError),
}

/// One ECB reference FX rate observation emitted by Frankfurter.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FrankfurterFxObservation {
    pub base_currency: String,
    pub quote_currency: String,
    pub rate: f64,
    pub ecb_date: String,
    pub license_class: String,
    pub redistribution_allowed: bool,
    pub attribution_text: String,
}

/// Parsed single-date Frankfurter FX response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FrankfurterFxSnapshot {
    pub base_currency: String,
    pub amount: f64,
    pub ecb_date: String,
    pub observations: Vec<FrankfurterFxObservation>,
    pub license_class: String,
    pub redistribution_allowed: bool,
    pub attribution_text: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLatestPayload {
    amount: f64,
    base: String,
    date: String,
    rates: BTreeMap<String, f64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRangePayload {
    amount: f64,
    base: String,
    start_date: String,
    end_date: String,
    rates: BTreeMap<String, BTreeMap<String, f64>>,
}

/// Parses a single-date Frankfurter JSON response (`/latest` or `/{YYYY-MM-DD}`).
pub fn parse_frankfurter_latest_json(
    raw_json: &str,
) -> Result<FrankfurterFxSnapshot, FrankfurterFxError> {
    if raw_json.len() > MAX_FRANKFURTER_JSON_BYTES {
        return Err(FrankfurterFxError::MalformedPayload {
            reason: format!("payload exceeded {MAX_FRANKFURTER_JSON_BYTES} bytes"),
        });
    }
    reject_duplicate_json_keys(raw_json).map_err(|e| FrankfurterFxError::MalformedPayload {
        reason: e.to_string(),
    })?;
    let raw: RawLatestPayload =
        serde_json::from_str(raw_json).map_err(|e| FrankfurterFxError::MalformedPayload {
            reason: e.to_string(),
        })?;
    validate_amount(raw.amount)?;
    let base = validate_iso_currency(&raw.base)?;
    let date = validate_iso_date(&raw.date)?;
    let observations = build_observations(&base, raw.amount, &date, &raw.rates)?;
    Ok(FrankfurterFxSnapshot {
        base_currency: base,
        amount: raw.amount,
        ecb_date: date,
        observations,
        license_class: FRANKFURTER_LICENSE_CLASS.to_owned(),
        redistribution_allowed: true,
        attribution_text: FRANKFURTER_ATTRIBUTION_TEXT.to_owned(),
    })
}

/// Parses a historical date-range Frankfurter JSON response (`/{start}..{end}`).
pub fn parse_frankfurter_range_json(
    raw_json: &str,
) -> Result<Vec<FrankfurterFxSnapshot>, FrankfurterFxError> {
    if raw_json.len() > MAX_FRANKFURTER_JSON_BYTES {
        return Err(FrankfurterFxError::MalformedPayload {
            reason: format!("payload exceeded {MAX_FRANKFURTER_JSON_BYTES} bytes"),
        });
    }
    reject_duplicate_json_keys(raw_json).map_err(|e| FrankfurterFxError::MalformedPayload {
        reason: e.to_string(),
    })?;
    let raw: RawRangePayload =
        serde_json::from_str(raw_json).map_err(|e| FrankfurterFxError::MalformedPayload {
            reason: e.to_string(),
        })?;
    validate_amount(raw.amount)?;
    let base = validate_iso_currency(&raw.base)?;
    let start = validate_iso_date(&raw.start_date)?;
    let end = validate_iso_date(&raw.end_date)?;
    if start > end {
        return Err(FrankfurterFxError::MalformedPayload {
            reason: format!("start_date {start} is after end_date {end}"),
        });
    }
    let mut out = Vec::with_capacity(raw.rates.len());
    for (date_str, rates) in raw.rates {
        let ecb_date = validate_iso_date(&date_str)?;
        if ecb_date < start || ecb_date > end {
            return Err(FrankfurterFxError::MalformedPayload {
                reason: format!("rate date {ecb_date} outside declared range {start}..={end}"),
            });
        }
        let observations = build_observations(&base, raw.amount, &ecb_date, &rates)?;
        out.push(FrankfurterFxSnapshot {
            base_currency: base.clone(),
            amount: raw.amount,
            ecb_date,
            observations,
            license_class: FRANKFURTER_LICENSE_CLASS.to_owned(),
            redistribution_allowed: true,
            attribution_text: FRANKFURTER_ATTRIBUTION_TEXT.to_owned(),
        });
    }
    Ok(out)
}

/// Fetches a Frankfurter FX snapshot for `date` (`None` = latest) using the
/// two-tier local [`ArchivalCache`]. Past dates (`date < today`) are cached
/// immutably so repeated lookups make zero outbound HTTP calls.
#[allow(clippy::too_many_arguments)]
pub async fn fetch_frankfurter_cached(
    base_url: &str,
    http: &BoundedHttpClient,
    cache: &ArchivalCache,
    base_currency: &str,
    symbols: &[&str],
    date: Option<&str>,
    now: DateTime<Utc>,
) -> Result<(FrankfurterFxSnapshot, bool), FrankfurterFxError> {
    let base = validate_iso_currency(base_currency)?;
    let mut norm_syms = Vec::with_capacity(symbols.len());
    for s in symbols {
        norm_syms.push(validate_iso_currency(s)?);
    }
    norm_syms.sort();
    norm_syms.dedup();
    let sym_csv = norm_syms.join(",");

    let today = now.date_naive();
    let (path, is_past, cache_date) = match date {
        Some(raw_date) => {
            let d = validate_iso_date(raw_date)?;
            let parsed = NaiveDate::parse_from_str(&d, "%Y-%m-%d").expect("validated");
            (format!("/{d}"), parsed < today, d)
        }
        None => ("/latest".to_owned(), false, "latest".to_owned()),
    };

    let cache_key = format!("frankfurter:{base}:{sym_csv}:{cache_date}");
    if let ArchivalLookup::Hit { payload, .. } = cache.get(&cache_key, now).await? {
        let json =
            String::from_utf8(payload).map_err(|_| FrankfurterFxError::MalformedPayload {
                reason: "cached Frankfurter JSON was not valid UTF-8".to_owned(),
            })?;
        return Ok((parse_frankfurter_latest_json(&json)?, true));
    }

    let url = if sym_csv.is_empty() {
        format!("{}{path}?from={base}", base_url.trim_end_matches('/'))
    } else {
        format!(
            "{}{path}?from={base}&to={sym_csv}",
            base_url.trim_end_matches('/')
        )
    };
    let req = ReadOnlyRequest::get(&url).with_header("Accept", "application/json");
    let resp = http.execute(&req).await?;
    let snapshot = parse_frankfurter_latest_json(&resp.body)?;

    let (tier, ttl) = if is_past {
        (CacheTier::Immutable, None)
    } else {
        (CacheTier::Volatile, Some(DEFAULT_FRANKFURTER_VOLATILE_TTL))
    };
    cache
        .put(
            &cache_key,
            "frankfurter_fx",
            tier,
            resp.body.as_bytes(),
            PutOptions {
                content_type: Some("application/json".to_owned()),
                ttl,
                ..PutOptions::default()
            },
            now,
        )
        .await?;

    Ok((snapshot, false))
}

fn build_observations(
    base: &str,
    amount: f64,
    ecb_date: &str,
    rates: &BTreeMap<String, f64>,
) -> Result<Vec<FrankfurterFxObservation>, FrankfurterFxError> {
    let mut out = Vec::with_capacity(rates.len());
    for (quote_raw, &raw_rate) in rates {
        let quote = validate_iso_currency(quote_raw)?;
        if !raw_rate.is_finite() || raw_rate <= 0.0 {
            return Err(FrankfurterFxError::MalformedPayload {
                reason: format!("invalid FX rate {raw_rate} for {base}/{quote} on {ecb_date}"),
            });
        }
        let normalized_rate = raw_rate / amount;
        if !normalized_rate.is_finite() || normalized_rate <= 0.0 {
            return Err(FrankfurterFxError::MalformedPayload {
                reason: format!(
                    "normalized FX rate overflowed/underflowed for {base}/{quote} on {ecb_date}"
                ),
            });
        }
        out.push(FrankfurterFxObservation {
            base_currency: base.to_owned(),
            quote_currency: quote,
            rate: normalized_rate,
            ecb_date: ecb_date.to_owned(),
            license_class: FRANKFURTER_LICENSE_CLASS.to_owned(),
            redistribution_allowed: true,
            attribution_text: FRANKFURTER_ATTRIBUTION_TEXT.to_owned(),
        });
    }
    Ok(out)
}

fn validate_amount(amount: f64) -> Result<(), FrankfurterFxError> {
    if !amount.is_finite() || amount <= 0.0 {
        return Err(FrankfurterFxError::MalformedPayload {
            reason: format!("invalid amount {amount}"),
        });
    }
    Ok(())
}

fn validate_iso_currency(raw: &str) -> Result<String, FrankfurterFxError> {
    let code = raw.trim().to_ascii_uppercase();
    if VALID_ISO_CURRENCIES.contains(&code.as_str()) {
        Ok(code)
    } else {
        Err(FrankfurterFxError::InvalidCurrency {
            code: raw.trim().to_owned(),
        })
    }
}

fn validate_iso_date(raw: &str) -> Result<String, FrankfurterFxError> {
    let trimmed = raw.trim();
    if trimmed.len() != 10 {
        return Err(FrankfurterFxError::InvalidDate {
            raw: trimmed.to_owned(),
        });
    }
    NaiveDate::parse_from_str(trimmed, "%Y-%m-%d").map_err(|_| {
        FrankfurterFxError::InvalidDate {
            raw: trimmed.to_owned(),
        }
    })?;
    Ok(trimmed.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http_client::HttpClientConfig;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::SystemTime;

    #[test]
    fn parses_latest_and_range_with_verbatim_reference_attribution() {
        let latest =
            r#"{"amount":1.0,"base":"USD","date":"2026-12-30","rates":{"EUR":0.9125,"JPY":154.2}}"#;
        let snap = parse_frankfurter_latest_json(latest).expect("latest");
        assert_eq!(snap.ecb_date, "2026-12-30");
        assert_eq!(
            snap.attribution_text,
            "reference rate — not a tradable quote"
        );
        assert_eq!(snap.license_class, "open_reference");
        assert_eq!(snap.observations.len(), 2);
        for obs in &snap.observations {
            assert_eq!(
                obs.attribution_text,
                "reference rate — not a tradable quote"
            );
            assert_eq!(obs.ecb_date, "2026-12-30");
            assert!(obs.redistribution_allowed);
        }

        let range = r#"{"amount":1.0,"base":"EUR","start_date":"2026-12-29","end_date":"2026-12-30","rates":{"2026-12-29":{"USD":1.09},"2026-12-30":{"USD":1.10}}}"#;
        let snaps = parse_frankfurter_range_json(range).expect("range");
        assert_eq!(snaps.len(), 2);
        assert_eq!(snaps[0].ecb_date, "2026-12-29");
        assert_eq!(snaps[1].observations[0].rate, 1.10);
        assert_eq!(
            snaps[1].observations[0].attribution_text,
            "reference rate — not a tradable quote"
        );
    }

    #[test]
    fn rejects_duplicate_keys_invalid_currencies_and_non_positive_rates() {
        let dup =
            r#"{"amount":1.0,"base":"USD","date":"2026-12-30","rates":{"EUR":0.91,"EUR":0.92}}"#;
        assert!(parse_frankfurter_latest_json(dup).is_err());

        let bad_ccy = r#"{"amount":1.0,"base":"USD","date":"2026-12-30","rates":{"ZZZ":1.5}}"#;
        assert!(matches!(
            parse_frankfurter_latest_json(bad_ccy),
            Err(FrankfurterFxError::InvalidCurrency { .. })
        ));

        let bad_rate = r#"{"amount":1.0,"base":"USD","date":"2026-12-30","rates":{"EUR":0.0}}"#;
        assert!(matches!(
            parse_frankfurter_latest_json(bad_rate),
            Err(FrankfurterFxError::MalformedPayload { .. })
        ));

        let overflow =
            r#"{"amount":1e-308,"base":"USD","date":"2026-12-30","rates":{"EUR":1e200}}"#;
        assert!(matches!(
            parse_frankfurter_latest_json(overflow),
            Err(FrankfurterFxError::MalformedPayload { .. })
        ));

        let underflow =
            r#"{"amount":1e308,"base":"USD","date":"2026-12-30","rates":{"EUR":1e-200}}"#;
        assert!(matches!(
            parse_frankfurter_latest_json(underflow),
            Err(FrankfurterFxError::MalformedPayload { .. })
        ));

        let out_of_range = r#"{"amount":1.0,"base":"EUR","start_date":"2026-12-29","end_date":"2026-12-30","rates":{"2026-12-28":{"USD":1.09}}}"#;
        assert!(matches!(
            parse_frankfurter_range_json(out_of_range),
            Err(FrankfurterFxError::MalformedPayload { .. })
        ));
    }

    #[tokio::test]
    async fn cached_past_date_makes_zero_outbound_http_calls_on_second_lookup() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let body = r#"{"amount":1.0,"base":"USD","date":"2026-12-29","rates":{"EUR":0.915}}"#;
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_c = Arc::clone(&hits);
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut req_buf = [0u8; 1024];
                let _ = sock.read(&mut req_buf).await;
                hits_c.fetch_add(1, Ordering::SeqCst);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let dir = std::env::temp_dir().join(format!(
            "tq-fx-cache-{}",
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let cache = ArchivalCache::open(&dir, 1024 * 1024).await.expect("cache");
        let http = BoundedHttpClient::new(HttpClientConfig::default()).expect("http");
        let now = DateTime::<Utc>::from(SystemTime::now());
        let base = format!("http://{addr}");

        let (first, hit1) = fetch_frankfurter_cached(
            &base,
            &http,
            &cache,
            "USD",
            &["EUR"],
            Some("2026-12-29"),
            now,
        )
        .await
        .expect("first fetch");
        assert!(!hit1);
        assert_eq!(
            first.attribution_text,
            "reference rate — not a tradable quote"
        );
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        let (second, hit2) = fetch_frankfurter_cached(
            &base,
            &http,
            &cache,
            "USD",
            &["EUR"],
            Some("2026-12-29"),
            now,
        )
        .await
        .expect("second cached lookup");
        assert!(hit2);
        assert_eq!(second, first);
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        server.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
