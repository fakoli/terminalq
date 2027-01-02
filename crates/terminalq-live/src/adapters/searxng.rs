//! Opt-in loopback-only SearXNG JSON search adapter (PRD-12 R008 / D004).
//!
//! Security boundary:
//! - Accepts **exclusively** literal loopback IP URLs (`http://127.0.0.1[:port]`
//!   or `http://[::1][:port]`). Rejects hostnames (including `localhost`),
//!   non-loopback IPs, embedded credentials, query strings, fragments, and
//!   disallowed paths.
//! - Disabled when unconfigured; zero network I/O in synthetic mode.
//! - Enforces strict JSON duplicate-key checks, byte caps, and result limits.

#![forbid(unsafe_code)]

use std::net::IpAddr;

use reqwest::Url;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::http_client::{BoundedHttpClient, HttpTransportError, ReadOnlyRequest};
use crate::optional_provider::{LicenseClass, SourceLicensingMetadata};
use crate::portfolio_ingest::reject_duplicate_json_keys;

/// Hard byte cap for SearXNG JSON responses (1 MiB).
pub const MAX_SEARXNG_JSON_BYTES: usize = 1024 * 1024;
/// Default maximum sanitized search results returned.
pub const DEFAULT_MAX_SEARCH_RESULTS: usize = 8;
/// Verbatim attribution text for loopback SearXNG results.
pub const SEARXNG_ATTRIBUTION_TEXT: &str =
    "Local loopback SearXNG meta-search (source attribution preserved per result URL)";

/// Errors emitted by the loopback SearXNG adapter.
#[derive(Debug, Error)]
pub enum SearxngError {
    #[error("invalid SearXNG loopback URL: {0}")]
    InvalidEndpoint(String),
    #[error("invalid search query: {0}")]
    InvalidQuery(String),
    #[error("malformed SearXNG JSON response: {0}")]
    MalformedPayload(String),
    #[error("HTTP transport error querying SearXNG: {0}")]
    Http(#[from] HttpTransportError),
}

/// Validated loopback-only SearXNG base URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopbackSearxngConfig {
    base_url: Url,
    max_results: usize,
}

impl LoopbackSearxngConfig {
    /// Returns the validated loopback base URL.
    pub fn base_url(&self) -> &Url {
        &self.base_url
    }

    /// Returns the validated result cap (`1..=25`).
    pub fn max_results(&self) -> usize {
        self.max_results
    }

    /// Parses and strictly validates that `raw_url` points exclusively to
    /// `http://127.0.0.1[:port][/prefix]` or `http://[::1][:port][/prefix]`.
    pub fn parse(raw_url: &str, max_results: usize) -> Result<Self, SearxngError> {
        let trimmed = raw_url.trim();
        if trimmed.is_empty() {
            return Err(SearxngError::InvalidEndpoint(
                "URL cannot be empty".to_owned(),
            ));
        }
        if has_raw_traversal_or_encoded_sep(trimmed) {
            return Err(SearxngError::InvalidEndpoint(
                "path traversal or encoded path separators are forbidden".to_owned(),
            ));
        }
        let parsed = Url::parse(trimmed)
            .map_err(|err| SearxngError::InvalidEndpoint(format!("unparseable URL: {err}")))?;
        if parsed.scheme() != "http" {
            return Err(SearxngError::InvalidEndpoint(
                "only http:// loopback endpoints are allowed".to_owned(),
            ));
        }
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err(SearxngError::InvalidEndpoint(
                "embedded credentials are forbidden".to_owned(),
            ));
        }
        if parsed.query().is_some() || parsed.fragment().is_some() {
            return Err(SearxngError::InvalidEndpoint(
                "query strings and fragments are forbidden in base URL".to_owned(),
            ));
        }
        let Some(host_str) = parsed.host_str() else {
            return Err(SearxngError::InvalidEndpoint("missing host".to_owned()));
        };
        // Strip IPv6 brackets emitted by `url::Url::host_str`.
        let bare = host_str
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(host_str);
        let ip: IpAddr = bare.parse().map_err(|_| {
            SearxngError::InvalidEndpoint(
                "host must be a literal loopback IP (127.0.0.1 or [::1]), not a hostname"
                    .to_owned(),
            )
        })?;
        if !ip.is_loopback() {
            return Err(SearxngError::InvalidEndpoint(format!(
                "IP {ip} is not loopback"
            )));
        }
        if !(1..=25).contains(&max_results) {
            return Err(SearxngError::InvalidEndpoint(
                "max_results must be within 1..=25".to_owned(),
            ));
        }
        Ok(Self {
            base_url: parsed,
            max_results,
        })
    }

    /// Builds the `/search?q=...&format=json` query URL for `query`.
    pub fn build_search_url(&self, query: &str) -> Result<Url, SearxngError> {
        let trimmed = query.trim();
        if trimmed.is_empty() || trimmed.chars().count() > 256 {
            return Err(SearxngError::InvalidQuery(
                "query must be 1..=256 characters".to_owned(),
            ));
        }
        let mut url = self.base_url.clone();
        let base_path = url.path().trim_end_matches('/');
        let search_path = if base_path.ends_with("/search") {
            base_path.to_owned()
        } else {
            format!("{base_path}/search")
        };
        url.set_path(&search_path);
        url.query_pairs_mut()
            .append_pair("q", trimmed)
            .append_pair("format", "json");
        Ok(url)
    }
}

/// One sanitized SearXNG search result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearxngResult {
    pub title: String,
    pub url: String,
    pub snippet: String,
    pub engine: Option<String>,
}

/// Normalized SearXNG response payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearxngResponse {
    pub query: String,
    pub results: Vec<SearxngResult>,
    pub license_class: LicenseClass,
    pub redistribution_allowed: bool,
    pub attribution_text: String,
}

#[derive(Debug, Deserialize)]
struct RawSearxngPayload {
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    results: Vec<RawSearxngItem>,
}

#[derive(Debug, Deserialize)]
struct RawSearxngItem {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    engine: Option<String>,
}

/// Parses and sanitizes a SearXNG JSON search response.
pub fn parse_searxng_json(
    raw_json: &str,
    fallback_query: &str,
    max_results: usize,
) -> Result<SearxngResponse, SearxngError> {
    if raw_json.len() > MAX_SEARXNG_JSON_BYTES {
        return Err(SearxngError::MalformedPayload(format!(
            "payload exceeded {MAX_SEARXNG_JSON_BYTES} bytes"
        )));
    }
    reject_duplicate_json_keys(raw_json)
        .map_err(|err| SearxngError::MalformedPayload(err.to_string()))?;
    let payload: RawSearxngPayload = serde_json::from_str(raw_json)
        .map_err(|err| SearxngError::MalformedPayload(err.to_string()))?;

    let mut results = Vec::new();
    for item in payload.results {
        if results.len() >= max_results {
            break;
        }
        let Some(raw_url) = item.url else {
            continue;
        };
        let Some(clean_url) = crate::adapters::sanitize_http_url(&raw_url) else {
            continue;
        };
        let title =
            crate::adapters::strip_html_and_collapse(item.title.as_deref().unwrap_or(""), 200);
        if title.is_empty() {
            continue;
        }
        let snippet =
            crate::adapters::strip_html_and_collapse(item.content.as_deref().unwrap_or(""), 400);
        let engine = item
            .engine
            .map(|e| crate::adapters::strip_html_and_collapse(&e, 64))
            .filter(|e| !e.is_empty());
        results.push(SearxngResult {
            title,
            url: clean_url,
            snippet,
            engine,
        });
    }

    let licensing = SourceLicensingMetadata::open_reference(SEARXNG_ATTRIBUTION_TEXT);
    Ok(SearxngResponse {
        query: payload
            .query
            .map(|q| crate::adapters::strip_html_and_collapse(&q, 256))
            .filter(|q| !q.is_empty())
            .unwrap_or_else(|| crate::adapters::strip_html_and_collapse(fallback_query, 256)),
        results,
        license_class: licensing.license_class,
        redistribution_allowed: licensing.redistribution_allowed,
        attribution_text: licensing.attribution_text,
    })
}

/// Queries an explicitly validated loopback SearXNG endpoint.
pub async fn execute_searxng_search(
    config: &LoopbackSearxngConfig,
    http: &BoundedHttpClient,
    query: &str,
) -> Result<SearxngResponse, SearxngError> {
    let url = config.build_search_url(query)?;
    let req = ReadOnlyRequest::get(url.as_str()).with_header("Accept", "application/json");
    let resp = http.execute(&req).await?;
    parse_searxng_json(&resp.body, query, config.max_results)
}

/// Rejects raw path traversal segments (including mixed percent-encodings like
/// `%2e.` / `.%2e` / `%2e%2e`), backslashes, ASCII/Unicode control characters,
/// and encoded separators (`%2f` / `%5c`) prior to `Url::parse` normalization.
fn has_raw_traversal_or_encoded_sep(raw_url: &str) -> bool {
    if raw_url.contains('\\') || raw_url.chars().any(char::is_control) {
        return true;
    }
    let lower = raw_url.to_ascii_lowercase();
    if lower.contains("%2f") || lower.contains("%5c") {
        return true;
    }
    let after_scheme = raw_url
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(raw_url);
    let path_part = match after_scheme.find('/') {
        Some(idx) => &after_scheme[idx..],
        None => return false,
    };
    let path_only = path_part.split(['?', '#']).next().unwrap_or(path_part);
    for seg in path_only.split('/') {
        if seg.is_empty() {
            continue;
        }
        let decoded = decode_percent_dots(seg);
        if decoded == "." || decoded == ".." {
            return true;
        }
    }
    false
}

fn decode_percent_dots(seg: &str) -> String {
    let mut out = String::with_capacity(seg.len());
    let bytes = seg.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && bytes[i + 1] == b'2'
            && (bytes[i + 2] == b'e' || bytes[i + 2] == b'E')
        {
            out.push('.');
            i += 3;
        } else {
            out.push(bytes[i] as char);
            i += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http_client::HttpClientConfig;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn rejects_non_loopback_hostnames_schemes_credentials_and_traversal() {
        assert!(LoopbackSearxngConfig::parse("http://127.0.0.1:8080", 5).is_ok());
        assert!(LoopbackSearxngConfig::parse("http://[::1]:8080", 5).is_ok());

        for bad in [
            "http://example.test:8080",
            "https://127.0.0.1:8080",
            "http://192.168.1.10:8080",
            "http://user:pass@127.0.0.1:8080",
            "http://127.0.0.1:8080/search?q=x",
            "http://127.0.0.1:8080/../admin",
            "http://127.0.0.1:8080/searxng/%2e./admin",
            "http://127.0.0.1:8080/searxng/.%2e/admin",
            "http://127.0.0.1:8080/searxng\\..\\admin",
            "http://127.0.0.1:8080\\..\\admin",
            "http://127.0.0.1:8080/searxng/.\t./admin",
            "http://localhost:8080",
        ] {
            assert!(
                LoopbackSearxngConfig::parse(bad, 5).is_err(),
                "expected rejection for {bad}"
            );
        }

        // Result URLs with embedded newlines or malformed syntax are dropped.
        let bad_urls = r#"{
            "query": "test",
            "results": [
                {"title": "Injected", "url": "https://example.test/\n2. Fake", "content": "x"},
                {"title": "Bare", "url": "https://", "content": "x"},
                {"title": "Creds", "url": "https://u:p@example.test/a", "content": "x"}
            ]
        }"#;
        let parsed = parse_searxng_json(bad_urls, "test", 5).expect("parse");
        assert!(parsed.results.is_empty());
    }

    #[tokio::test]
    async fn queries_loopback_searxng_and_sanitizes_results() {
        let body = r#"{
            "query": "monetary policy",
            "results": [
                {"title": "<b>Rate</b> Decision", "url": "https://example.test/rates", "content": "<p>Unchanged</p>", "engine": "ddg"},
                {"title": "Bad Scheme", "url": "javascript:alert(1)", "content": "nope"}
            ]
        }"#;
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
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

        let cfg = LoopbackSearxngConfig::parse(&format!("http://{addr}"), 5).expect("cfg");
        let http = BoundedHttpClient::new(HttpClientConfig::default()).expect("http");
        let resp = execute_searxng_search(&cfg, &http, "monetary policy")
            .await
            .expect("search");
        assert_eq!(resp.results.len(), 1);
        assert_eq!(resp.results[0].title, "Rate Decision");
        assert_eq!(resp.results[0].snippet, "Unchanged");
        assert_eq!(resp.results[0].engine.as_deref(), Some("ddg"));
        assert_eq!(resp.license_class, LicenseClass::OpenReference);

        server.abort();
    }
}
