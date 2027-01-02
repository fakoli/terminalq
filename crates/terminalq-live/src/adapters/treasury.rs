//! Native pure-Rust US Treasury daily nominal par (`1M–30Y`) and TIPS real
//! (`5Y–30Y`) yield curve XML adapters with two-tier archival caching
//! (PRD-12 R005 / D001 / D003).
//!
//! Missing tenors and holiday dates remain explicit `None` — values are never
//! interpolated or zero-filled. Reuses `sec_filings::parse_safe_xml` for strict
//! XXE/DTD rejection and depth/element bounds.

#![forbid(unsafe_code)]

use std::time::Duration;

use chrono::{DateTime, Datelike, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::adapters::sec_filings::{SecFilingsError, XmlElement, parse_safe_xml};
use crate::archival_cache::{
    ArchivalCache, ArchivalCacheError, ArchivalLookup, CacheTier, PutOptions,
};
use crate::http_client::{BoundedHttpClient, HttpTransportError, ReadOnlyRequest};

/// Canonical US Treasury XML feed base URL.
pub const TREASURY_XML_BASE_URL: &str =
    "https://home.treasury.gov/resource-center/data-chart-center/interest-rates/pages/xml";
/// Hard byte cap for Treasury yield curve XML documents (8 MiB).
pub const MAX_TREASURY_XML_BYTES: usize = 8 * 1024 * 1024;
/// Default volatile TTL for current-day Treasury curve checks (4 hours).
pub const DEFAULT_TREASURY_VOLATILE_TTL: Duration = Duration::from_secs(4 * 3600);
/// Verbatim public-domain attribution string.
pub const TREASURY_ATTRIBUTION_TEXT: &str =
    "U.S. Department of the Treasury — Daily Treasury Yield Curve Rates (public domain)";
pub const TREASURY_LICENSE_CLASS: &str = "open_government";

/// Supported US Treasury daily curve families.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TreasuryCurveKind {
    NominalPar,
    TipsReal,
}

impl TreasuryCurveKind {
    pub const fn feed_data_param(self) -> &'static str {
        match self {
            Self::NominalPar => "daily_treasury_yield_curve",
            Self::TipsReal => "daily_treasury_real_yield_curve",
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NominalPar => "nominal_par",
            Self::TipsReal => "tips_real",
        }
    }
}

/// Errors emitted by the US Treasury XML adapter.
#[derive(Debug, Error)]
pub enum TreasuryError {
    #[error("unsafe or malformed Treasury XML: {0}")]
    Xml(#[from] SecFilingsError),
    #[error("invalid Treasury yield value '{value}' for tenor '{tenor}' on {date}")]
    InvalidYield {
        date: String,
        tenor: &'static str,
        value: String,
    },
    #[error("invalid Treasury date '{raw}': must be YYYY-MM-DD or RFC3339 prefix")]
    InvalidDate { raw: String },
    #[error("invalid Treasury URL or year: {0}")]
    InvalidRequest(String),
    #[error("HTTP transport error fetching Treasury curve: {0}")]
    Http(#[from] HttpTransportError),
    #[error("archival cache error: {0}")]
    Cache(#[from] ArchivalCacheError),
}

/// Nominal Treasury par yield curve tenors (`1M–30Y`), preserving explicit `None`
/// for omitted or holiday tenors without interpolation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NominalParCurve {
    pub date: String,
    pub m1: Option<f64>,
    pub m1_5: Option<f64>,
    pub m2: Option<f64>,
    pub m3: Option<f64>,
    pub m4: Option<f64>,
    pub m6: Option<f64>,
    pub y1: Option<f64>,
    pub y2: Option<f64>,
    pub y3: Option<f64>,
    pub y5: Option<f64>,
    pub y7: Option<f64>,
    pub y10: Option<f64>,
    pub y20: Option<f64>,
    pub y30: Option<f64>,
    pub license_class: String,
    pub redistribution_allowed: bool,
    pub attribution_text: String,
}

impl NominalParCurve {
    pub fn has_any_rate(&self) -> bool {
        [
            self.m1, self.m1_5, self.m2, self.m3, self.m4, self.m6, self.y1, self.y2, self.y3,
            self.y5, self.y7, self.y10, self.y20, self.y30,
        ]
        .iter()
        .any(Option::is_some)
    }

    pub fn spread_10y_2y_bps(&self) -> Option<f64> {
        Some((self.y10? - self.y2?) * 100.0)
    }
}

/// TIPS real yield curve tenors (`5Y–30Y`: `5Y, 7Y, 10Y, 20Y, 30Y`), preserving
/// explicit `None` for omitted or holiday tenors without interpolation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TipsRealCurve {
    pub date: String,
    pub y5: Option<f64>,
    pub y7: Option<f64>,
    pub y10: Option<f64>,
    pub y20: Option<f64>,
    pub y30: Option<f64>,
    pub license_class: String,
    pub redistribution_allowed: bool,
    pub attribution_text: String,
}

impl TipsRealCurve {
    pub fn has_any_rate(&self) -> bool {
        [self.y5, self.y7, self.y10, self.y20, self.y30]
            .iter()
            .any(Option::is_some)
    }
}

/// One parsed daily Treasury observation (either nominal par or TIPS real).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "curve_kind", rename_all = "snake_case")]
pub enum TreasuryCurveObservation {
    NominalPar(NominalParCurve),
    TipsReal(TipsRealCurve),
}

impl TreasuryCurveObservation {
    pub fn date(&self) -> &str {
        match self {
            Self::NominalPar(c) => &c.date,
            Self::TipsReal(c) => &c.date,
        }
    }
}

/// Parses a US Treasury daily nominal par yield curve (`1M–30Y`) XML feed safely.
pub fn parse_treasury_nominal_xml(raw_xml: &str) -> Result<Vec<NominalParCurve>, TreasuryError> {
    let root = parse_safe_xml(raw_xml, MAX_TREASURY_XML_BYTES)?;
    let mut curves = Vec::new();
    for props in collect_entry_properties(&root) {
        let Some(date) = parse_new_date(props)? else {
            continue;
        };
        curves.push(NominalParCurve {
            m1: parse_tenor(props, "BC_1MONTH", &date)?,
            m1_5: parse_tenor(props, "BC_1_5MONTH", &date)?,
            m2: parse_tenor(props, "BC_2MONTH", &date)?,
            m3: parse_tenor(props, "BC_3MONTH", &date)?,
            m4: parse_tenor(props, "BC_4MONTH", &date)?,
            m6: parse_tenor(props, "BC_6MONTH", &date)?,
            y1: parse_tenor(props, "BC_1YEAR", &date)?,
            y2: parse_tenor(props, "BC_2YEAR", &date)?,
            y3: parse_tenor(props, "BC_3YEAR", &date)?,
            y5: parse_tenor(props, "BC_5YEAR", &date)?,
            y7: parse_tenor(props, "BC_7YEAR", &date)?,
            y10: parse_tenor(props, "BC_10YEAR", &date)?,
            y20: parse_tenor(props, "BC_20YEAR", &date)?,
            y30: parse_tenor(props, "BC_30YEAR", &date)?,
            date,
            license_class: TREASURY_LICENSE_CLASS.to_owned(),
            redistribution_allowed: true,
            attribution_text: TREASURY_ATTRIBUTION_TEXT.to_owned(),
        });
    }
    curves.sort_by(|a, b| a.date.cmp(&b.date));
    Ok(curves)
}

/// Parses a US Treasury daily TIPS real yield curve (`5Y–30Y`) XML feed safely.
pub fn parse_treasury_tips_xml(raw_xml: &str) -> Result<Vec<TipsRealCurve>, TreasuryError> {
    let root = parse_safe_xml(raw_xml, MAX_TREASURY_XML_BYTES)?;
    let mut curves = Vec::new();
    for props in collect_entry_properties(&root) {
        let Some(date) = parse_new_date(props)? else {
            continue;
        };
        curves.push(TipsRealCurve {
            y5: parse_tenor(props, "TC_5YEAR", &date)?,
            y7: parse_tenor(props, "TC_7YEAR", &date)?,
            y10: parse_tenor(props, "TC_10YEAR", &date)?,
            y20: parse_tenor(props, "TC_20YEAR", &date)?,
            y30: parse_tenor(props, "TC_30YEAR", &date)?,
            date,
            license_class: TREASURY_LICENSE_CLASS.to_owned(),
            redistribution_allowed: true,
            attribution_text: TREASURY_ATTRIBUTION_TEXT.to_owned(),
        });
    }
    curves.sort_by(|a, b| a.date.cmp(&b.date));
    Ok(curves)
}

/// Fetches a Treasury yield curve XML document for `year` using the two-tier
/// local [`ArchivalCache`]. Past calendar years are cached immutably (zero
/// outbound HTTP on cache hit); the current year uses TTL-bounded volatile caching.
#[allow(clippy::too_many_arguments)]
pub async fn fetch_treasury_xml_cached(
    base_url: &str,
    http: &BoundedHttpClient,
    cache: &ArchivalCache,
    curve_kind: TreasuryCurveKind,
    year: i32,
    now: DateTime<Utc>,
) -> Result<(Vec<TreasuryCurveObservation>, bool), TreasuryError> {
    if !(1990..=2100).contains(&year) {
        return Err(TreasuryError::InvalidRequest(format!(
            "year {year} outside supported range 1990..=2100"
        )));
    }
    let today_year = now.year();
    let is_past_year = year < today_year;
    let tier = if is_past_year {
        CacheTier::Immutable
    } else {
        CacheTier::Volatile
    };
    let cache_key = format!("treasury:{}:year:{year}", curve_kind.as_str());

    if let ArchivalLookup::Hit { payload, .. } = cache.get(&cache_key, now).await? {
        let xml = String::from_utf8(payload).map_err(|_| {
            TreasuryError::InvalidRequest("cached Treasury XML was not valid UTF-8".to_owned())
        })?;
        return Ok((parse_by_kind(&xml, curve_kind)?, true));
    }

    let url = format!(
        "{}?data={}&field_tdr_date_value={year}",
        base_url.trim_end_matches('/'),
        curve_kind.feed_data_param()
    );
    let req = ReadOnlyRequest::get(&url).with_header("Accept", "application/xml, text/xml");
    let resp = http.execute(&req).await?;
    let parsed = parse_by_kind(&resp.body, curve_kind)?;

    let ttl = if is_past_year {
        None
    } else {
        Some(DEFAULT_TREASURY_VOLATILE_TTL)
    };
    cache
        .put(
            &cache_key,
            "us_treasury",
            tier,
            resp.body.as_bytes(),
            PutOptions {
                content_type: Some("application/xml".to_owned()),
                ttl,
                ..PutOptions::default()
            },
            now,
        )
        .await?;

    Ok((parsed, false))
}

fn parse_by_kind(
    raw_xml: &str,
    curve_kind: TreasuryCurveKind,
) -> Result<Vec<TreasuryCurveObservation>, TreasuryError> {
    match curve_kind {
        TreasuryCurveKind::NominalPar => Ok(parse_treasury_nominal_xml(raw_xml)?
            .into_iter()
            .map(TreasuryCurveObservation::NominalPar)
            .collect()),
        TreasuryCurveKind::TipsReal => Ok(parse_treasury_tips_xml(raw_xml)?
            .into_iter()
            .map(TreasuryCurveObservation::TipsReal)
            .collect()),
    }
}

fn collect_entry_properties(root: &XmlElement) -> Vec<&XmlElement> {
    let mut out = Vec::new();
    for entry in root.children_named("entry") {
        if let Some(content) = entry.child("content") {
            if let Some(props) = content.child("properties") {
                out.push(props);
            }
        }
    }
    out
}

fn parse_new_date(props: &XmlElement) -> Result<Option<String>, TreasuryError> {
    let Some(raw) = props.child_text("NEW_DATE") else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() < 10
        || (bytes.len() > 10 && bytes[10] != b'T')
        || !bytes[..4].iter().all(u8::is_ascii_digit)
        || bytes[4] != b'-'
        || !bytes[5..7].iter().all(u8::is_ascii_digit)
        || bytes[7] != b'-'
        || !bytes[8..10].iter().all(u8::is_ascii_digit)
    {
        return Err(TreasuryError::InvalidDate {
            raw: trimmed.to_owned(),
        });
    }
    let date_prefix = &trimmed[..10];
    NaiveDate::parse_from_str(date_prefix, "%Y-%m-%d").map_err(|_| TreasuryError::InvalidDate {
        raw: trimmed.to_owned(),
    })?;
    Ok(Some(date_prefix.to_owned()))
}

fn parse_tenor(
    props: &XmlElement,
    tag: &'static str,
    date: &str,
) -> Result<Option<f64>, TreasuryError> {
    let Some(text) = props.child_text(tag) else {
        return Ok(None);
    };
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("n/a") {
        return Ok(None);
    }
    let val = trimmed
        .parse::<f64>()
        .map_err(|_| TreasuryError::InvalidYield {
            date: date.to_owned(),
            tenor: tag,
            value: trimmed.to_owned(),
        })?;
    if !val.is_finite() {
        return Err(TreasuryError::InvalidYield {
            date: date.to_owned(),
            tenor: tag,
            value: trimmed.to_owned(),
        });
    }
    Ok(Some(val))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOMINAL_FIXTURE: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<feed xmlns="http://www.w3.org/2005/Atom"
      xmlns:d="http://schemas.microsoft.com/ado/2007/08/dataservices"
      xmlns:m="http://schemas.microsoft.com/ado/2007/08/dataservices/metadata">
  <entry>
    <content type="application/xml">
      <m:properties>
        <d:NEW_DATE m:type="Edm.DateTime">2026-12-30T00:00:00</d:NEW_DATE>
        <d:BC_1MONTH>4.32</d:BC_1MONTH>
        <d:BC_3MONTH>4.29</d:BC_3MONTH>
        <d:BC_1YEAR>4.15</d:BC_1YEAR>
        <d:BC_2YEAR>4.20</d:BC_2YEAR>
        <d:BC_10YEAR>4.55</d:BC_10YEAR>
        <d:BC_30YEAR>4.78</d:BC_30YEAR>
      </m:properties>
    </content>
  </entry>
  <entry>
    <content type="application/xml">
      <m:properties>
        <d:NEW_DATE m:type="Edm.DateTime">2026-12-25T00:00:00</d:NEW_DATE>
        <d:BC_10YEAR m:null="true"></d:BC_10YEAR>
      </m:properties>
    </content>
  </entry>
</feed>"#;

    const TIPS_FIXTURE: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<feed xmlns="http://www.w3.org/2005/Atom"
      xmlns:d="http://schemas.microsoft.com/ado/2007/08/dataservices"
      xmlns:m="http://schemas.microsoft.com/ado/2007/08/dataservices/metadata">
  <entry>
    <content type="application/xml">
      <m:properties>
        <d:NEW_DATE m:type="Edm.DateTime">2026-12-30T00:00:00</d:NEW_DATE>
        <d:TC_5YEAR>1.85</d:TC_5YEAR>
        <d:TC_7YEAR>1.98</d:TC_7YEAR>
        <d:TC_10YEAR>2.12</d:TC_10YEAR>
        <d:TC_30YEAR>2.34</d:TC_30YEAR>
      </m:properties>
    </content>
  </entry>
</feed>"#;

    #[test]
    fn treasury_nominal_and_tips_preserve_missing_tenors_and_holidays() {
        let nominal = parse_treasury_nominal_xml(NOMINAL_FIXTURE).expect("nominal");
        assert_eq!(nominal.len(), 2);
        assert_eq!(nominal[0].date, "2026-12-25");
        assert!(!nominal[0].has_any_rate());
        assert_eq!(nominal[0].y10, None);

        let d = &nominal[1];
        assert_eq!(d.date, "2026-12-30");
        assert_eq!(d.m1, Some(4.32));
        assert_eq!(d.m1_5, None);
        assert_eq!(d.m2, None);
        assert_eq!(d.m4, None);
        assert_eq!(d.y2, Some(4.20));
        assert_eq!(d.y10, Some(4.55));
        assert_eq!(d.y20, None);
        assert_eq!(d.y30, Some(4.78));
        assert!((d.spread_10y_2y_bps().expect("spread") - 35.0).abs() < 1e-6);
        assert_eq!(d.license_class, "open_government");
        assert!(d.redistribution_allowed);

        let tips = parse_treasury_tips_xml(TIPS_FIXTURE).expect("tips");
        assert_eq!(tips.len(), 1);
        assert_eq!(tips[0].y5, Some(1.85));
        assert_eq!(tips[0].y7, Some(1.98));
        assert_eq!(tips[0].y10, Some(2.12));
        assert_eq!(tips[0].y20, None);
        assert_eq!(tips[0].y30, Some(2.34));
    }

    #[test]
    fn treasury_rejects_xxe_and_malformed_yield_values() {
        let xxe =
            r#"<!DOCTYPE feed [<!ENTITY boom SYSTEM "file:///etc/passwd">]><feed>&boom;</feed>"#;
        assert!(matches!(
            parse_treasury_nominal_xml(xxe),
            Err(TreasuryError::Xml(_))
        ));

        let bad_val = r#"<feed><entry><content><properties><NEW_DATE>2026-12-30T00:00:00</NEW_DATE><BC_10YEAR>abc</BC_10YEAR></properties></content></entry></feed>"#;
        assert!(matches!(
            parse_treasury_nominal_xml(bad_val),
            Err(TreasuryError::InvalidYield {
                tenor: "BC_10YEAR",
                ..
            })
        ));

        for bad_date in ["2026-2-5", "2026-02-05garbage", "2026/02/05"] {
            let xml = format!(
                r#"<feed><entry><content><properties><NEW_DATE>{bad_date}</NEW_DATE><BC_10YEAR>4.5</BC_10YEAR></properties></content></entry></feed>"#
            );
            assert!(
                matches!(
                    parse_treasury_nominal_xml(&xml),
                    Err(TreasuryError::InvalidDate { .. })
                ),
                "must reject non-canonical date {bad_date}"
            );
        }
    }

    #[tokio::test]
    async fn cached_past_year_treasury_xml_makes_zero_outbound_http_calls_on_second_lookup() {
        use crate::http_client::HttpClientConfig;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::SystemTime;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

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
                    "HTTP/1.1 200 OK\r\nContent-Type: application/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    NOMINAL_FIXTURE.len(),
                    NOMINAL_FIXTURE
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let dir = std::env::temp_dir().join(format!(
            "tq-treasury-cache-{}",
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let cache = ArchivalCache::open(&dir, 1024 * 1024).await.expect("cache");
        let http = BoundedHttpClient::new(HttpClientConfig::default()).expect("http");
        let now = DateTime::<Utc>::from(SystemTime::now());
        let base = format!("http://{addr}/xml");

        let (first, hit1) = fetch_treasury_xml_cached(
            &base,
            &http,
            &cache,
            TreasuryCurveKind::NominalPar,
            2025,
            now,
        )
        .await
        .expect("first fetch");
        assert!(!hit1);
        assert_eq!(first.len(), 2);
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        let (second, hit2) = fetch_treasury_xml_cached(
            &base,
            &http,
            &cache,
            TreasuryCurveKind::NominalPar,
            2025,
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
