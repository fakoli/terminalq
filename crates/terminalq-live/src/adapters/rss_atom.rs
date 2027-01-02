//! Polite pure-Rust RSS 2.0 and Atom 1.0 feed reader with a hard `>= 15 minute`
//! per-feed polling floor and conditional-GET archival caching
//! (PRD-12 R007 / D003).
//!
//! Guarantees:
//! - Reuses [`sec_filings::parse_safe_xml`] for strict DTD/XXE rejection,
//!   depth limits, and byte caps.
//! - Enforces [`MIN_FEED_POLL_INTERVAL`] (900 seconds = 15 minutes): polling a
//!   feed again within 15 minutes returns the cached snapshot without
//!   contacting the upstream host.
//! - Strips HTML markup and collapses whitespace in titles and snippets.

#![forbid(unsafe_code)]

use std::time::Duration;

use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::adapters::sec_filings::{SecFilingsError, XmlElement, parse_safe_xml};
use crate::archival_cache::{
    ArchivalCache, ArchivalCacheError, ArchivalLookup, CacheTier, PutOptions,
};
use crate::http_client::{BoundedHttpClient, HttpTransportError, ReadOnlyRequest};
use crate::optional_provider::{LicenseClass, SourceLicensingMetadata};

/// Hard minimum polling interval per feed (15 minutes = 900 seconds).
pub const MIN_FEED_POLL_INTERVAL: Duration = Duration::from_secs(15 * 60);
/// Hard byte cap for RSS/Atom XML payloads (2 MiB).
pub const MAX_FEED_XML_BYTES: usize = 2 * 1024 * 1024;
/// Maximum number of feed items retained per snapshot.
pub const MAX_FEED_ITEMS: usize = 100;
/// Maximum UTF-8 character count retained for sanitized entry summaries.
pub const MAX_FEED_SUMMARY_CHARS: usize = 500;
/// Provider identifier used in [`ArchivalCache`].
pub const RSS_ATOM_PROVIDER_ID: &str = "rss_atom";
/// Default attribution text for user/operator-configured public feeds.
pub const RSS_ATOM_ATTRIBUTION_TEXT: &str =
    "Public RSS/Atom feed (attribution retained per feed source)";

/// Errors emitted by the RSS/Atom reader.
#[derive(Debug, Error)]
pub enum RssAtomError {
    #[error("unsafe or malformed feed XML: {0}")]
    Xml(#[from] SecFilingsError),
    #[error("invalid feed URL or parameter: {0}")]
    InvalidInput(String),
    #[error("unsupported feed root element '{0}' (expected rss, feed, or rdf)")]
    UnsupportedRoot(String),
    #[error("HTTP transport error fetching feed: {0}")]
    Http(#[from] HttpTransportError),
    #[error("archival cache error: {0}")]
    Cache(#[from] ArchivalCacheError),
}

/// One normalized RSS 2.0 or Atom 1.0 feed entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedEntry {
    pub title: String,
    pub link: Option<String>,
    pub published_at: Option<String>,
    pub summary: Option<String>,
    pub guid: Option<String>,
}

/// Parsed RSS/Atom feed snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedSnapshot {
    pub feed_title: Option<String>,
    pub feed_format: String,
    pub fetched_at_utc: String,
    pub entries: Vec<FeedEntry>,
    pub license_class: LicenseClass,
    pub redistribution_allowed: bool,
    pub attribution_text: String,
}

/// Parses an RSS 2.0 or Atom 1.0 XML feed safely using `parse_safe_xml`.
pub fn parse_feed_xml(
    raw_xml: &str,
    fetched_at: DateTime<Utc>,
) -> Result<FeedSnapshot, RssAtomError> {
    let root = parse_safe_xml(raw_xml, MAX_FEED_XML_BYTES)?;
    let root_name = root.local_name.to_ascii_lowercase();
    let licensing = SourceLicensingMetadata::open_reference(RSS_ATOM_ATTRIBUTION_TEXT);
    let fetched_at_utc = fetched_at.to_rfc3339_opts(SecondsFormat::Secs, true);

    let (feed_title, feed_format, entries) = match root_name.as_str() {
        "rss" => {
            let channel = root.child("channel").unwrap_or(&root);
            let title = channel.child_text("title").map(|s| sanitize_text(&s, 200));
            let entries = channel
                .children_named("item")
                .take(MAX_FEED_ITEMS)
                .map(parse_rss_item)
                .collect();
            (title, "rss_2_0".to_owned(), entries)
        }
        "rdf" => {
            let title = root
                .child("channel")
                .and_then(|c| c.child_text("title"))
                .map(|s| sanitize_text(&s, 200));
            let entries = root
                .children_named("item")
                .take(MAX_FEED_ITEMS)
                .map(parse_rss_item)
                .collect();
            (title, "rss_rdf".to_owned(), entries)
        }
        "feed" => {
            let title = root.child_text("title").map(|s| sanitize_text(&s, 200));
            let atom_links = extract_atom_entry_hrefs(raw_xml);
            let entries = root
                .children_named("entry")
                .take(MAX_FEED_ITEMS)
                .enumerate()
                .map(|(idx, el)| {
                    parse_atom_entry(el, atom_links.get(idx).and_then(|o| o.as_deref()))
                })
                .collect();
            (title, "atom_1_0".to_owned(), entries)
        }
        other => return Err(RssAtomError::UnsupportedRoot(other.to_owned())),
    };

    Ok(FeedSnapshot {
        feed_title,
        feed_format,
        fetched_at_utc,
        entries,
        license_class: licensing.license_class,
        redistribution_allowed: licensing.redistribution_allowed,
        attribution_text: licensing.attribution_text,
    })
}

/// Fetches an RSS/Atom feed while enforcing the hard `>= 15 minute` polling floor.
///
/// Returns `(snapshot, from_cache)`. If a cached snapshot was stored within the
/// last `effective_poll_floor` (`max(requested_ttl, MIN_FEED_POLL_INTERVAL)`),
/// returns it immediately with zero outbound HTTP calls.
pub async fn fetch_feed_cached(
    feed_url: &str,
    http: &BoundedHttpClient,
    cache: &ArchivalCache,
    requested_ttl: Option<Duration>,
    now: DateTime<Utc>,
) -> Result<(FeedSnapshot, bool), RssAtomError> {
    let trimmed_url = feed_url.trim();
    if trimmed_url.is_empty() || trimmed_url.len() > 2048 {
        return Err(RssAtomError::InvalidInput(
            "feed_url must be 1..=2048 bytes".to_owned(),
        ));
    }
    let effective_ttl = requested_ttl
        .unwrap_or(MIN_FEED_POLL_INTERVAL)
        .max(MIN_FEED_POLL_INTERVAL);
    let cache_key = feed_cache_key(trimmed_url);

    if let ArchivalLookup::Hit {
        meta,
        payload,
        expired,
    } = cache.get(&cache_key, now).await?
    {
        let cached_snap: FeedSnapshot = serde_json::from_slice(&payload).map_err(|err| {
            RssAtomError::InvalidInput(format!("corrupt cached feed snapshot: {err}"))
        })?;
        // Hard >= 15m floor: even if an older cache entry had a shorter TTL,
        // verify elapsed time since stored_at before contacting upstream.
        let within_floor = DateTime::parse_from_rfc3339(&meta.stored_at)
            .map(|dt| {
                let age = now.signed_duration_since(dt.with_timezone(&Utc));
                age < chrono::Duration::seconds(MIN_FEED_POLL_INTERVAL.as_secs() as i64)
            })
            .unwrap_or(false);
        if !expired || within_floor {
            return Ok((cached_snap, true));
        }
    }

    let req = ReadOnlyRequest::get(trimmed_url).with_header(
        "Accept",
        "application/atom+xml, application/rss+xml, application/xml, text/xml",
    );

    let resp = http.execute(&req).await?;
    let snapshot = parse_feed_xml(&resp.body, now)?;
    let serialized = serde_json::to_vec(&snapshot)
        .map_err(|err| RssAtomError::InvalidInput(format!("failed to serialize feed: {err}")))?;
    cache
        .put(
            &cache_key,
            RSS_ATOM_PROVIDER_ID,
            CacheTier::Volatile,
            &serialized,
            PutOptions {
                content_type: Some("application/json".to_owned()),
                ttl: Some(effective_ttl),
                ..PutOptions::default()
            },
            now,
        )
        .await?;

    Ok((snapshot, false))
}

fn feed_cache_key(feed_url: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(feed_url.as_bytes());
    let digest = crate::portfolio_ingest::hex_lower(&hasher.finalize());
    format!("rss_atom:feed:{}", &digest[..32])
}

fn parse_rss_item(el: &XmlElement) -> FeedEntry {
    let title = el
        .child_text("title")
        .map(|s| sanitize_text(&s, 200))
        .unwrap_or_default();
    let link = el.child_text("link").and_then(sanitize_http_url);
    let published_at = el.child_text("pubDate").map(|s| sanitize_text(&s, 80));
    let summary = el
        .child_text("description")
        .or_else(|| el.child_text("encoded"))
        .map(|s| sanitize_text(&s, MAX_FEED_SUMMARY_CHARS))
        .filter(|s| !s.is_empty());
    let guid = el.child_text("guid").map(|s| sanitize_text(&s, 240));
    FeedEntry {
        title,
        link,
        published_at,
        summary,
        guid,
    }
}

fn parse_atom_entry(el: &XmlElement, attr_href: Option<&str>) -> FeedEntry {
    let title = el
        .child_text("title")
        .map(|s| sanitize_text(&s, 200))
        .unwrap_or_default();
    let link = attr_href
        .map(str::to_owned)
        .or_else(|| el.child_text("link"))
        .and_then(sanitize_http_url);
    let published_at = el
        .child_text("updated")
        .or_else(|| el.child_text("published"))
        .map(|s| sanitize_text(&s, 80));
    let summary = el
        .child_text("summary")
        .or_else(|| el.child_text("content"))
        .map(|s| sanitize_text(&s, MAX_FEED_SUMMARY_CHARS))
        .filter(|s| !s.is_empty());
    let guid = el.child_text("id").map(|s| sanitize_text(&s, 240));
    FeedEntry {
        title,
        link,
        published_at,
        summary,
        guid,
    }
}

/// Extracts the first `<link ... href="..."/>` attribute inside each `<entry>...</entry>`
/// block on XML already validated by `parse_safe_xml`.
fn extract_atom_entry_hrefs(raw_xml: &str) -> Vec<Option<String>> {
    let mut out = Vec::new();
    let mut rest = raw_xml;
    while out.len() < MAX_FEED_ITEMS {
        let Some(start_idx) = rest.find("<entry") else {
            break;
        };
        let after_start = &rest[start_idx..];
        let Some(end_rel) = after_start.find("</entry>") else {
            break;
        };
        let block = &after_start[..end_rel];
        let href = extract_first_link_href(block);
        out.push(href);
        rest = &after_start[end_rel + "</entry>".len()..];
    }
    out
}

fn extract_first_link_href(entry_xml: &str) -> Option<String> {
    let mut rest = entry_xml;
    while let Some(pos) = rest.find("<link") {
        let after = &rest[pos + "<link".len()..];
        let Some(next_char) = after.chars().next() else {
            break;
        };
        if !next_char.is_ascii_whitespace() && next_char != '/' && next_char != '>' {
            rest = after;
            continue;
        }
        let tag_end = after.find('>')?;
        let attrs = &after[..tag_end];
        if let Some(href_pos) = attrs.find("href=") {
            let val_part = &attrs[href_pos + "href=".len()..];
            let mut chars = val_part.chars();
            let quote = chars.next()?;
            if quote == '"' || quote == '\'' {
                let inner = &val_part[1..];
                if let Some(close) = inner.find(quote) {
                    return Some(inner[..close].trim().to_owned());
                }
            }
        }
        rest = &after[tag_end + 1..];
    }
    None
}

fn sanitize_http_url(raw: String) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
        Some(trimmed.chars().take(1024).collect())
    } else {
        None
    }
}

fn sanitize_text(raw: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(raw.len().min(max_chars));
    let mut in_tag = false;
    let mut last_was_space = true;
    for ch in raw.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                if !last_was_space {
                    out.push(' ');
                    last_was_space = true;
                }
            }
            _ if in_tag => {}
            c if c.is_whitespace() => {
                if !last_was_space {
                    out.push(' ');
                    last_was_space = true;
                }
            }
            c if !c.is_control() => {
                out.push(c);
                last_was_space = false;
            }
            _ => {}
        }
        if out.chars().count() >= max_chars {
            break;
        }
    }
    out.trim().to_owned()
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

    fn sample_rss() -> &'static str {
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0">
  <channel>
    <title>Central Bank Releases</title>
    <item>
      <title>Policy Statement</title>
      <link>https://example.test/releases/policy</link>
      <pubDate>Wed, 27 Jan 2027 19:00:00 GMT</pubDate>
      <description>&lt;p&gt;Rates held steady.&lt;/p&gt;</description>
      <guid>policy-2027-01</guid>
    </item>
  </channel>
</rss>"#
    }

    fn sample_atom() -> &'static str {
        r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <title>Research Wire</title>
  <entry>
    <title>Macro Note</title>
    <id>tag:example.test,2027:note-1</id>
    <updated>2027-01-27T19:00:00Z</updated>
    <link rel="alternate" href="https://example.test/notes/1"/>
    <summary>Quarterly GDP update.</summary>
  </entry>
</feed>"#
    }

    #[test]
    fn parses_rss_and_atom_and_rejects_dtd_xxe() {
        let now = DateTime::<Utc>::from(SystemTime::now());
        let rss = parse_feed_xml(sample_rss(), now).expect("rss");
        assert_eq!(rss.feed_format, "rss_2_0");
        assert_eq!(rss.entries.len(), 1);
        assert_eq!(
            rss.entries[0].link.as_deref(),
            Some("https://example.test/releases/policy")
        );

        let atom = parse_feed_xml(sample_atom(), now).expect("atom");
        assert_eq!(atom.feed_format, "atom_1_0");
        assert_eq!(
            atom.entries[0].link.as_deref(),
            Some("https://example.test/notes/1")
        );

        let xxe = r#"<!DOCTYPE rss [<!ENTITY x SYSTEM "file:///etc/passwd">]><rss><channel><item><title>&x;</title></item></channel></rss>"#;
        assert!(parse_feed_xml(xxe, now).is_err());
    }

    #[tokio::test]
    async fn enforces_15_minute_floor_without_second_upstream_contact() {
        let dir = std::env::temp_dir().join(format!(
            "tq-rss-test-{}",
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .expect("epoch")
                .as_nanos()
        ));
        let cache = ArchivalCache::open(&dir.join("cache"), 8 * 1024 * 1024)
            .await
            .expect("cache");
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = Arc::clone(&hits);
        let body = sample_rss().to_owned();
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                hits_srv.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 1024];
                let _ = sock.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/rss+xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let http = BoundedHttpClient::new(HttpClientConfig::default()).expect("http");
        let feed_url = format!("http://{addr}/feed.xml");
        let t0 = DateTime::<Utc>::from(SystemTime::now());

        let (_, hit1) = fetch_feed_cached(
            &feed_url,
            &http,
            &cache,
            Some(Duration::from_secs(10)), // Below floor: clamped to 15m!
            t0,
        )
        .await
        .expect("first fetch");
        assert!(!hit1);
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // 5 minutes later: MUST return cached snapshot without contacting upstream.
        let t5 = t0 + chrono::Duration::minutes(5);
        let (_, hit2) = fetch_feed_cached(&feed_url, &http, &cache, None, t5)
            .await
            .expect("cached fetch");
        assert!(hit2);
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // 16 minutes later: floor expired, upstream is contacted again.
        let t16 = t0 + chrono::Duration::minutes(16);
        let (_, hit3) = fetch_feed_cached(&feed_url, &http, &cache, None, t16)
            .await
            .expect("refetch");
        assert!(!hit3);
        assert_eq!(hits.load(Ordering::SeqCst), 2);

        server.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
