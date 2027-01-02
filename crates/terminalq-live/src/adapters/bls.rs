//! Native pure-Rust BLS Public Data API v2 adapter with explicit revision
//! vintage retention, two-tier archival caching, and persistent SQLite daily
//! quota enforcement (PRD-12 R002 / R006 / D001 / D003).
//!
//! Guarantees:
//! - Strictly read-only HTTP `GET` via [`BoundedHttpClient`].
//! - Enforces [`SqliteQuotaStore`] UTC-day ceilings before every outbound
//!   request on cache miss so process restarts never reset upstream quotas.
//! - Never reads ambient `*_API_KEY` environment variables; callers must
//!   explicitly indicate whether a vault-backed registered key is used.
//! - Explicitly retains original vs. revised values and vintage timestamps
//!   when BLS revises historical observations.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::time::Duration;

use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::archival_cache::{
    ArchivalCache, ArchivalCacheError, ArchivalLookup, CacheTier, PutOptions,
};
use crate::http_client::{BoundedHttpClient, HttpTransportError, ReadOnlyRequest};
use crate::optional_provider::{LicenseClass, SourceLicensingMetadata};
use crate::portfolio_ingest::{hex_lower, reject_duplicate_json_keys};
use crate::quota_store::{
    BLS_KEYLESS_DAILY_LIMIT, BLS_REGISTERED_DAILY_LIMIT, QuotaError, SqliteQuotaStore,
};

/// Canonical BLS Public Data API v2 base URL.
pub const BLS_API_V2_BASE_URL: &str = "https://api.bls.gov/publicAPI/v2/timeseries/data";
/// Provider identifier used in [`SqliteQuotaStore`] and [`ArchivalCache`].
pub const BLS_PROVIDER_ID: &str = "bls";
/// Hard byte cap for BLS JSON payloads (4 MiB).
pub const MAX_BLS_JSON_BYTES: usize = 4 * 1024 * 1024;
/// Default volatile TTL for BLS series refreshes (6 hours).
pub const DEFAULT_BLS_VOLATILE_TTL: Duration = Duration::from_secs(6 * 3600);
/// Verbatim public-domain attribution string.
pub const BLS_ATTRIBUTION_TEXT: &str = "U.S. Bureau of Labor Statistics (BLS.gov) cannot vouch for the data or analyses derived from these data after the data have been retrieved from BLS.gov.";

/// Errors returned by the BLS adapter.
#[derive(Debug, Error)]
pub enum BlsError {
    #[error("invalid BLS request: {0}")]
    InvalidRequest(String),
    #[error("malformed BLS JSON payload: {0}")]
    MalformedPayload(String),
    #[error("BLS API returned non-success status '{status}': {message}")]
    ApiRejected { status: String, message: String },
    #[error("daily quota error: {0}")]
    Quota(#[from] QuotaError),
    #[error("HTTP transport error fetching BLS series: {0}")]
    Http(#[from] HttpTransportError),
    #[error("archival cache error: {0}")]
    Cache(#[from] ArchivalCacheError),
}

/// Footnote attached to a single BLS observation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlsFootnote {
    pub code: String,
    pub text: String,
}

/// One normalized BLS series observation with explicit revision vintage fields.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlsObservation {
    pub series_id: String,
    pub year: i32,
    pub period: String,
    pub period_name: Option<String>,
    pub value: f64,
    pub is_preliminary: bool,
    pub footnotes: Vec<BlsFootnote>,
    /// Populated when a later vintage revises a previously recorded value.
    pub original_value: Option<f64>,
    /// Populated alongside `original_value` with the latest revised value.
    pub revised_value: Option<f64>,
    /// RFC3339 UTC timestamp recording when the current vintage was observed.
    pub vintage_date: Option<String>,
    /// RFC3339 UTC timestamp recording when `original_value` was first observed.
    pub original_vintage_date: Option<String>,
    pub license_class: LicenseClass,
    pub redistribution_allowed: bool,
    pub attribution_text: String,
}

impl BlsObservation {
    /// Stable period key `(series_id, year, period)` used for vintage comparison.
    pub fn period_key(&self) -> (String, i32, String) {
        (self.series_id.clone(), self.year, self.period.clone())
    }
}

/// Parsed BLS series snapshot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlsSeriesSnapshot {
    pub series_id: String,
    pub observations: Vec<BlsObservation>,
    pub licensing: SourceLicensingMetadata,
}

#[derive(Debug, Deserialize)]
struct RawBlsEnvelope {
    status: String,
    #[serde(default)]
    message: Vec<String>,
    #[serde(rename = "Results")]
    results: Option<RawBlsResults>,
}

#[derive(Debug, Deserialize)]
struct RawBlsResults {
    #[serde(default)]
    series: Vec<RawBlsSeries>,
}

#[derive(Debug, Deserialize)]
struct RawBlsSeries {
    #[serde(rename = "seriesID")]
    series_id: String,
    #[serde(default)]
    data: Vec<RawBlsDatum>,
}

#[derive(Debug, Deserialize)]
struct RawBlsDatum {
    year: String,
    period: String,
    #[serde(rename = "periodName")]
    period_name: Option<String>,
    value: String,
    #[serde(default)]
    footnotes: Vec<RawBlsFootnote>,
}

#[derive(Debug, Deserialize)]
struct RawBlsFootnote {
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    text: Option<String>,
}

/// Validates a BLS series identifier (e.g. `CUSR0000SA0`, `CES0000000001`).
pub fn validate_bls_series_id(raw: &str) -> Result<String, BlsError> {
    if raw.is_empty() || raw.len() > 32 {
        return Err(BlsError::InvalidRequest(
            "series_id must be 1..=32 uppercase ASCII alphanumeric characters".to_owned(),
        ));
    }
    if !raw
        .bytes()
        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
    {
        return Err(BlsError::InvalidRequest(
            "series_id must contain only uppercase ASCII letters and digits".to_owned(),
        ));
    }
    Ok(raw.to_owned())
}

/// Returns the licensing metadata attached to every BLS observation.
pub fn bls_licensing() -> SourceLicensingMetadata {
    SourceLicensingMetadata::open_government(BLS_ATTRIBUTION_TEXT)
}

/// Parses a BLS Public Data API v2 JSON response into normalized snapshots.
pub fn parse_bls_v2_json(
    raw_json: &str,
    observed_at: DateTime<Utc>,
) -> Result<Vec<BlsSeriesSnapshot>, BlsError> {
    if raw_json.len() > MAX_BLS_JSON_BYTES {
        return Err(BlsError::MalformedPayload(format!(
            "payload exceeded {MAX_BLS_JSON_BYTES} bytes"
        )));
    }
    reject_duplicate_json_keys(raw_json)
        .map_err(|err| BlsError::MalformedPayload(err.to_string()))?;

    let envelope: RawBlsEnvelope = serde_json::from_str(raw_json)
        .map_err(|err| BlsError::MalformedPayload(err.to_string()))?;
    if envelope.status != "REQUEST_SUCCEEDED" {
        let joined = if envelope.message.is_empty() {
            "no diagnostic message".to_owned()
        } else {
            envelope.message.join("; ")
        };
        return Err(BlsError::ApiRejected {
            status: envelope.status,
            message: joined.chars().take(240).collect(),
        });
    }
    let Some(results) = envelope.results else {
        return Err(BlsError::MalformedPayload(
            "missing Results object in REQUEST_SUCCEEDED payload".to_owned(),
        ));
    };

    let vintage_date = observed_at.to_rfc3339_opts(SecondsFormat::Secs, true);
    let licensing = bls_licensing();
    let mut snapshots = Vec::with_capacity(results.series.len());

    for raw_series in results.series {
        let series_id = validate_bls_series_id(&raw_series.series_id)?;
        let mut observations = Vec::with_capacity(raw_series.data.len());
        for datum in raw_series.data {
            let year: i32 = datum.year.parse().map_err(|_| {
                BlsError::MalformedPayload(format!("invalid year '{}'", datum.year))
            })?;
            if !(1900..=2100).contains(&year) {
                return Err(BlsError::MalformedPayload(format!(
                    "year {year} outside 1900..=2100"
                )));
            }
            if datum.period.is_empty()
                || datum.period.len() > 8
                || !datum
                    .period
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
            {
                return Err(BlsError::MalformedPayload(format!(
                    "invalid period '{}'",
                    datum.period
                )));
            }
            let value: f64 = datum.value.parse().map_err(|_| {
                BlsError::MalformedPayload(format!(
                    "invalid numeric value '{}' for {series_id} {year}-{}",
                    datum.value, datum.period
                ))
            })?;
            if !value.is_finite() {
                return Err(BlsError::MalformedPayload(format!(
                    "non-finite value for {series_id} {year}-{}",
                    datum.period
                )));
            }
            let footnotes: Vec<BlsFootnote> = datum
                .footnotes
                .into_iter()
                .filter_map(|f| {
                    let code = f.code.unwrap_or_default().trim().to_owned();
                    let text = f.text.unwrap_or_default().trim().to_owned();
                    if code.is_empty() && text.is_empty() {
                        None
                    } else {
                        Some(BlsFootnote { code, text })
                    }
                })
                .collect();
            let is_preliminary = footnotes.iter().any(|f| {
                f.code.eq_ignore_ascii_case("P") || f.text.to_ascii_lowercase().contains("prelim")
            });

            observations.push(BlsObservation {
                series_id: series_id.clone(),
                year,
                period: datum.period,
                period_name: datum.period_name.filter(|s| !s.trim().is_empty()),
                value,
                is_preliminary,
                footnotes,
                original_value: None,
                revised_value: None,
                vintage_date: Some(vintage_date.clone()),
                original_vintage_date: None,
                license_class: licensing.license_class,
                redistribution_allowed: licensing.redistribution_allowed,
                attribution_text: licensing.attribution_text.clone(),
            });
        }
        observations.sort_by(|a, b| (a.year, &a.period).cmp(&(b.year, &b.period)));
        snapshots.push(BlsSeriesSnapshot {
            series_id,
            observations,
            licensing: licensing.clone(),
        });
    }

    Ok(snapshots)
}

/// Merges a newly fetched BLS observation slice with a prior vintage slice.
///
/// Whenever a historical `(series_id, year, period)` value changes, both the
/// original value/vintage and the revised value/vintage are retained explicitly.
pub fn merge_bls_vintages(
    previous: &[BlsObservation],
    latest: &[BlsObservation],
) -> Vec<BlsObservation> {
    merge_bls_vintages_with_flag(previous, latest).0
}

fn merge_bls_vintages_with_flag(
    previous: &[BlsObservation],
    latest: &[BlsObservation],
) -> (Vec<BlsObservation>, bool) {
    let mut prev_map: BTreeMap<(String, i32, String), &BlsObservation> = BTreeMap::new();
    for obs in previous {
        prev_map.insert(obs.period_key(), obs);
    }

    let mut has_new_revision = false;
    let mut merged = Vec::with_capacity(latest.len());
    for obs in latest {
        let mut next = obs.clone();
        if let Some(prev) = prev_map.get(&obs.period_key()) {
            let changed = (prev.value - obs.value).abs() > 1e-12;
            if changed {
                has_new_revision = true;
                let first_val = prev.original_value.unwrap_or(prev.value);
                let first_vintage = prev
                    .original_vintage_date
                    .clone()
                    .or_else(|| prev.vintage_date.clone());
                next.original_value = Some(first_val);
                next.revised_value = Some(obs.value);
                next.original_vintage_date = first_vintage;
            } else if prev.original_value.is_some() {
                next.original_value = prev.original_value;
                next.revised_value = prev.revised_value;
                next.original_vintage_date = prev.original_vintage_date.clone();
            }
        }
        merged.push(next);
    }
    merged
        .sort_by(|a, b| (&a.series_id, a.year, &a.period).cmp(&(&b.series_id, b.year, &b.period)));
    (merged, has_new_revision)
}

/// Fetches a BLS series over HTTP `GET`, enforcing persistent SQLite daily
/// quotas on cache miss, caching volatile responses in [`ArchivalCache`], and
/// retaining immutable superseded revision vintages whenever historical values change.
///
/// Keyless mode only; use [`fetch_bls_series_cached_with_key`] when supplying an
/// explicit vault/file-backed BLS registration key.
#[allow(clippy::too_many_arguments)]
pub async fn fetch_bls_series_cached(
    base_url: &str,
    http: &BoundedHttpClient,
    cache: &ArchivalCache,
    quota_store: &SqliteQuotaStore,
    series_id: &str,
    start_year: i32,
    end_year: i32,
    registered_key_configured: bool,
    now: DateTime<Utc>,
) -> Result<(BlsSeriesSnapshot, bool), BlsError> {
    if registered_key_configured {
        return Err(BlsError::InvalidRequest(
            "registered BLS API key transport requires fetch_bls_series_cached_with_key".to_owned(),
        ));
    }
    fetch_bls_series_cached_with_key(
        base_url,
        http,
        cache,
        quota_store,
        series_id,
        start_year,
        end_year,
        None,
        now,
    )
    .await
}

/// Fetches a BLS series over HTTP `GET` with an optional explicit BLS
/// registration key (never read from ambient environment variables).
///
/// When `registration_key` is `Some(key)`, validates the key fail-closed before
/// charging quota or opening a socket, charges against
/// [`BLS_REGISTERED_DAILY_LIMIT`], and attaches `registrationkey` as a
/// sensitive query parameter redacted from locators and diagnostics.
#[allow(clippy::too_many_arguments)]
pub async fn fetch_bls_series_cached_with_key(
    base_url: &str,
    http: &BoundedHttpClient,
    cache: &ArchivalCache,
    quota_store: &SqliteQuotaStore,
    series_id: &str,
    start_year: i32,
    end_year: i32,
    registration_key: Option<&str>,
    now: DateTime<Utc>,
) -> Result<(BlsSeriesSnapshot, bool), BlsError> {
    let valid_series = validate_bls_series_id(series_id)?;
    if !(1900..=2100).contains(&start_year)
        || !(1900..=2100).contains(&end_year)
        || start_year > end_year
    {
        return Err(BlsError::InvalidRequest(format!(
            "invalid year range {start_year}..={end_year}"
        )));
    }
    let (daily_limit, validated_key) = match registration_key {
        Some(raw) => {
            if raw.is_empty() || raw.len() > 128 || !raw.bytes().all(|b| b.is_ascii_graphic()) {
                return Err(BlsError::InvalidRequest(
                    "invalid BLS registration key format".to_owned(),
                ));
            }
            (BLS_REGISTERED_DAILY_LIMIT, Some(raw))
        }
        None => (BLS_KEYLESS_DAILY_LIMIT, None),
    };

    let cache_key = format!("bls:series:{valid_series}:{start_year}:{end_year}");
    let mut previous_observations: Option<Vec<BlsObservation>> = None;

    if let ArchivalLookup::Hit {
        payload, expired, ..
    } = cache.get(&cache_key, now).await?
    {
        let cached_snap: BlsSeriesSnapshot = serde_json::from_slice(&payload)
            .map_err(|err| BlsError::MalformedPayload(format!("corrupt cached BLS JSON: {err}")))?;
        if !expired {
            return Ok((cached_snap, true));
        }
        previous_observations = Some(cached_snap.observations);
    }

    quota_store
        .try_consume(BLS_PROVIDER_ID, 1, daily_limit, now)
        .await?;

    let url = format!("{}/{}", base_url.trim_end_matches('/'), valid_series);
    let mut req = ReadOnlyRequest::get(&url)
        .with_query_param("startyear", start_year.to_string())
        .with_query_param("endyear", end_year.to_string())
        .with_header("Accept", "application/json");
    if let Some(key) = validated_key {
        req = req.with_sensitive_query_param("registrationkey", key);
    }
    let resp = http.execute(&req).await?;
    let mut parsed = parse_bls_v2_json(&resp.body, now)?;
    let mut snapshot = parsed
        .drain(..)
        .find(|s| s.series_id == valid_series)
        .ok_or_else(|| {
            BlsError::MalformedPayload(format!("BLS payload omitted requested {valid_series}"))
        })?;

    if let Some(prev_obs) = previous_observations {
        let (merged, has_new_revision) =
            merge_bls_vintages_with_flag(&prev_obs, &snapshot.observations);
        if has_new_revision {
            let prev_bytes = serde_json::to_vec(&prev_obs)
                .map_err(|err| BlsError::MalformedPayload(err.to_string()))?;
            let mut hasher = Sha256::new();
            hasher.update(&prev_bytes);
            let digest = hex_lower(&hasher.finalize());
            let vintage_key = format!(
                "bls:vintage:{valid_series}:{start_year}:{end_year}:{}",
                &digest[..16]
            );
            cache
                .put(
                    &vintage_key,
                    BLS_PROVIDER_ID,
                    CacheTier::Immutable,
                    &prev_bytes,
                    PutOptions {
                        content_type: Some("application/json".to_owned()),
                        ..PutOptions::default()
                    },
                    now,
                )
                .await?;
        }
        snapshot.observations = merged;
    }

    let serialized =
        serde_json::to_vec(&snapshot).map_err(|err| BlsError::MalformedPayload(err.to_string()))?;
    cache
        .put(
            &cache_key,
            BLS_PROVIDER_ID,
            CacheTier::Volatile,
            &serialized,
            PutOptions {
                content_type: Some("application/json".to_owned()),
                ttl: Some(DEFAULT_BLS_VOLATILE_TTL),
                ..PutOptions::default()
            },
            now,
        )
        .await?;

    Ok((snapshot, false))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http_client::HttpClientConfig;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::SystemTime;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn test_now() -> DateTime<Utc> {
        DateTime::<Utc>::from(SystemTime::now())
    }

    fn sample_bls_v1() -> &'static str {
        r#"{
            "status": "REQUEST_SUCCEEDED",
            "responseTime": 42,
            "message": [],
            "Results": {
                "series": [{
                    "seriesID": "CES0000000001",
                    "data": [{
                        "year": "2026",
                        "period": "M11",
                        "periodName": "November",
                        "value": "159100",
                        "footnotes": [{"code": "P", "text": "preliminary"}]
                    }]
                }]
            }
        }"#
    }

    fn sample_bls_v2_revised() -> &'static str {
        r#"{
            "status": "REQUEST_SUCCEEDED",
            "responseTime": 38,
            "message": [],
            "Results": {
                "series": [{
                    "seriesID": "CES0000000001",
                    "data": [{
                        "year": "2026",
                        "period": "M11",
                        "periodName": "November",
                        "value": "159225",
                        "footnotes": [{"code": "R", "text": "revised"}]
                    }]
                }]
            }
        }"#
    }

    #[test]
    fn retains_original_and_revised_vintage_values() {
        let t1 = DateTime::parse_from_rfc3339("2026-12-04T13:30:00Z")
            .expect("t1")
            .with_timezone(&Utc);
        let t2 = DateTime::parse_from_rfc3339("2027-01-08T13:30:00Z")
            .expect("t2")
            .with_timezone(&Utc);

        let v1 = parse_bls_v2_json(sample_bls_v1(), t1).expect("v1");
        assert!(v1[0].observations[0].is_preliminary);
        assert_eq!(v1[0].observations[0].value, 159100.0);
        assert_eq!(v1[0].observations[0].original_value, None);
        assert_eq!(
            v1[0].observations[0].license_class,
            LicenseClass::OpenGovernment
        );

        let v2 = parse_bls_v2_json(sample_bls_v2_revised(), t2).expect("v2");
        let merged = merge_bls_vintages(&v1[0].observations, &v2[0].observations);
        assert_eq!(merged.len(), 1);
        let obs = &merged[0];
        assert!(!obs.is_preliminary);
        assert_eq!(obs.value, 159225.0);
        assert_eq!(obs.original_value, Some(159100.0));
        assert_eq!(obs.revised_value, Some(159225.0));
        assert_eq!(
            obs.original_vintage_date.as_deref(),
            Some("2026-12-04T13:30:00Z")
        );
        assert_eq!(obs.vintage_date.as_deref(), Some("2027-01-08T13:30:00Z"));

        // Subsequent unchanged vintage must NOT flag a new revision.
        let t3 = DateTime::parse_from_rfc3339("2027-02-05T13:30:00Z")
            .expect("t3")
            .with_timezone(&Utc);
        let v3 = parse_bls_v2_json(sample_bls_v2_revised(), t3).expect("v3");
        let (merged_same, has_new_rev) = merge_bls_vintages_with_flag(&merged, &v3[0].observations);
        assert!(!has_new_rev);
        assert_eq!(merged_same[0].original_value, Some(159100.0));
        assert_eq!(merged_same[0].revised_value, Some(159225.0));
    }

    #[test]
    fn rejects_duplicate_keys_and_non_success_status() {
        let now = test_now();
        let dup = r#"{"status":"REQUEST_SUCCEEDED","status":"REQUEST_SUCCEEDED"}"#;
        assert!(parse_bls_v2_json(dup, now).is_err());

        let rejected = r#"{"status":"REQUEST_NOT_PROCESSED","message":["daily threshold reached"],"Results":null}"#;
        assert!(matches!(
            parse_bls_v2_json(rejected, now),
            Err(BlsError::ApiRejected { .. })
        ));
    }

    #[tokio::test]
    async fn quota_persists_across_store_reopen_and_cache_avoids_second_hit() {
        let dir = std::env::temp_dir().join(format!(
            "tq-bls-test-{}",
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .expect("epoch")
                .as_nanos()
        ));
        let cache = ArchivalCache::open(&dir.join("cache"), 16 * 1024 * 1024)
            .await
            .expect("cache");
        let quota_path = dir.join("quota.sqlite3");
        let now = test_now();

        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = Arc::clone(&hits);
        let body = sample_bls_v1().to_owned();
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                hits_srv.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 1024];
                let _ = sock.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let http = BoundedHttpClient::new(HttpClientConfig {
            max_response_bytes: MAX_BLS_JSON_BYTES,
            ..HttpClientConfig::default()
        })
        .expect("http");
        let base_url = format!("http://{addr}/publicAPI/v2/timeseries/data");

        let store1 = SqliteQuotaStore::open(&quota_path).await.expect("store1");
        let (snap1, from_cache1) = fetch_bls_series_cached(
            &base_url,
            &http,
            &cache,
            &store1,
            "CES0000000001",
            2026,
            2026,
            false,
            now,
        )
        .await
        .expect("first fetch");
        assert!(!from_cache1);
        assert_eq!(snap1.observations.len(), 1);
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // Second call hits cache with zero extra HTTP call and zero quota charge.
        let (_, from_cache2) = fetch_bls_series_cached(
            &base_url,
            &http,
            &cache,
            &store1,
            "CES0000000001",
            2026,
            2026,
            false,
            now,
        )
        .await
        .expect("second fetch");
        assert!(from_cache2);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        drop(store1);

        // Reopen quota store to simulate process restart: prior count persists.
        let store2 = SqliteQuotaStore::open(&quota_path).await.expect("store2");
        let remaining = store2
            .remaining(BLS_PROVIDER_ID, BLS_KEYLESS_DAILY_LIMIT, now)
            .await
            .expect("remaining");
        assert_eq!(remaining, BLS_KEYLESS_DAILY_LIMIT - 1);

        server.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn registered_key_uses_registered_quota_and_redacts_invalid_keys() {
        let dir = std::env::temp_dir().join(format!(
            "tq-bls-reg-test-{}",
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .expect("epoch")
                .as_nanos()
        ));
        let cache = ArchivalCache::open(&dir.join("cache"), 8 * 1024 * 1024)
            .await
            .expect("cache");
        let quota_path = dir.join("quotas.sqlite");
        let store = SqliteQuotaStore::open(&quota_path).await.expect("store");
        let hits = Arc::new(AtomicUsize::new(0));
        let saw_key = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let hits_srv = Arc::clone(&hits);
        let saw_key_srv = Arc::clone(&saw_key);
        let body = sample_bls_v1().to_owned();
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                hits_srv.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req_line = String::from_utf8_lossy(&buf[..n]);
                if req_line.contains("registrationkey=bls_synthetic_reg_key_01") {
                    saw_key_srv.store(true, Ordering::SeqCst);
                }
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let http = BoundedHttpClient::new(HttpClientConfig {
            max_response_bytes: MAX_BLS_JSON_BYTES,
            ..HttpClientConfig::default()
        })
        .expect("http");
        let base_url = format!("http://{addr}/publicAPI/v2/timeseries/data");
        let now = test_now();

        for bad in ["", "bad key", "a\nb"] {
            let err = fetch_bls_series_cached_with_key(
                &base_url,
                &http,
                &cache,
                &store,
                "CES0000000001",
                2026,
                2026,
                Some(bad),
                now,
            )
            .await
            .expect_err("invalid key must fail closed");
            assert!(matches!(err, BlsError::InvalidRequest(_)));
        }
        assert_eq!(hits.load(Ordering::SeqCst), 0);

        let (snap, from_cache) = fetch_bls_series_cached_with_key(
            &base_url,
            &http,
            &cache,
            &store,
            "CES0000000001",
            2026,
            2026,
            Some("bls_synthetic_reg_key_01"),
            now,
        )
        .await
        .expect("registered fetch");
        assert!(!from_cache);
        assert_eq!(snap.observations.len(), 1);
        assert!(saw_key.load(Ordering::SeqCst));
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert_eq!(
            store
                .remaining(BLS_PROVIDER_ID, BLS_REGISTERED_DAILY_LIMIT, now)
                .await
                .expect("remaining"),
            BLS_REGISTERED_DAILY_LIMIT - 1
        );

        // Invalid registration keys still fail closed on a fresh cache hit.
        let cached_err = fetch_bls_series_cached_with_key(
            &base_url,
            &http,
            &cache,
            &store,
            "CES0000000001",
            2026,
            2026,
            Some("bad key"),
            now,
        )
        .await
        .expect_err("invalid key must fail closed even on cache hit");
        assert!(matches!(cached_err, BlsError::InvalidRequest(_)));

        server.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
