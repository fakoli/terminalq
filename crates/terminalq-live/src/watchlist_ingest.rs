//! Strict CSV and JSON ingestion for local watchlist files.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::portfolio_ingest::{
    IngestError, PortfolioIngestFormat, PortfolioIngestOptions, ValidationIssue, hex_lower,
    parse_rfc4180_csv, read_bounded_utf8_file, validate_symbol,
};

/// Maximum UTF-8 byte length permitted for optional watchlist text fields.
const MAX_WATCHLIST_TEXT_BYTES: usize = 512;

/// Optional watchlist priority tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WatchlistPriority {
    High,
    Medium,
    Low,
}

impl WatchlistPriority {
    fn parse(raw: &str, row: Option<usize>, field: &str) -> Result<Self, ValidationIssue> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "high" => Ok(Self::High),
            "medium" => Ok(Self::Medium),
            "low" => Ok(Self::Low),
            other => Err(ValidationIssue {
                field: field.to_string(),
                row,
                code: "invalid_priority".to_string(),
                message: format!(
                    "unknown watchlist priority {other:?}; expected high, medium, or low"
                ),
            }),
        }
    }
}

/// Validated single entry in a local watchlist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchlistEntry {
    pub symbol: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sector: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<WatchlistPriority>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

/// Validated local watchlist with canonical SHA-256 content digest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidatedWatchlist {
    pub entries: Vec<WatchlistEntry>,
    pub content_sha256: String,
}

impl ValidatedWatchlist {
    /// Returns `true` if the watchlist contains the given uppercase symbol.
    pub fn contains_symbol(&self, symbol: &str) -> bool {
        self.entries.iter().any(|e| e.symbol == symbol)
    }
}

fn clean_optional_text(
    raw: Option<String>,
    row: Option<usize>,
    field: &str,
) -> Result<Option<String>, ValidationIssue> {
    let Some(text) = raw else {
        return Ok(None);
    };
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > MAX_WATCHLIST_TEXT_BYTES {
        return Err(ValidationIssue {
            field: field.to_string(),
            row,
            code: "field_too_long".to_string(),
            message: format!("{field} exceeds maximum length of {MAX_WATCHLIST_TEXT_BYTES} bytes"),
        });
    }
    Ok(Some(trimmed.to_string()))
}

struct RawWatchlistRow {
    symbol: String,
    name: Option<String>,
    sector: Option<String>,
    priority: Option<String>,
    notes: Option<String>,
    row_index: usize,
}

fn finalize_watchlist(rows: Vec<RawWatchlistRow>) -> Result<ValidatedWatchlist, IngestError> {
    if rows.is_empty() {
        return Err(IngestError::ValidationFailed {
            issues: vec![ValidationIssue {
                field: "watchlist".to_string(),
                row: None,
                code: "empty_watchlist".to_string(),
                message: "watchlist must contain at least one symbol".to_string(),
            }],
        });
    }

    let mut issues = Vec::new();
    let mut seen = HashSet::with_capacity(rows.len());
    let mut entries = Vec::with_capacity(rows.len());

    for row in rows {
        let r = Some(row.row_index);
        let symbol = match validate_symbol(&row.symbol, r, "symbol") {
            Ok(sym) => sym,
            Err(issue) => {
                issues.push(issue);
                continue;
            }
        };
        if !seen.insert(symbol.clone()) {
            issues.push(ValidationIssue {
                field: "symbol".to_string(),
                row: r,
                code: "duplicate_symbol".to_string(),
                message: format!("duplicate watchlist symbol: {symbol}"),
            });
            continue;
        }

        let name = match clean_optional_text(row.name, r, "name") {
            Ok(v) => v,
            Err(issue) => {
                issues.push(issue);
                None
            }
        };
        let sector = match clean_optional_text(row.sector, r, "sector") {
            Ok(v) => v,
            Err(issue) => {
                issues.push(issue);
                None
            }
        };
        let notes = match clean_optional_text(row.notes, r, "notes") {
            Ok(v) => v,
            Err(issue) => {
                issues.push(issue);
                None
            }
        };
        let priority = match row
            .priority
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(p) => match WatchlistPriority::parse(p, r, "priority") {
                Ok(v) => Some(v),
                Err(issue) => {
                    issues.push(issue);
                    None
                }
            },
            None => None,
        };

        entries.push(WatchlistEntry {
            symbol,
            name,
            sector,
            priority,
            notes,
        });
    }

    if !issues.is_empty() {
        return Err(IngestError::ValidationFailed { issues });
    }

    let mut hasher = Sha256::new();
    hasher.update(b"terminalq-live-watchlist-v1\n");
    let mut sorted: Vec<_> = entries.iter().collect();
    sorted.sort_by(|a, b| a.symbol.cmp(&b.symbol));
    for entry in sorted {
        hasher.update(entry.symbol.as_bytes());
        hasher.update(b"\n");
    }
    let content_sha256 = hex_lower(&hasher.finalize());

    Ok(ValidatedWatchlist {
        entries,
        content_sha256,
    })
}

/// Parses and validates a watchlist CSV payload using pure-Rust RFC 4180 parsing.
///
/// Required column: `symbol`.
/// Optional columns: `name`, `sector`, `priority`, `notes` (or `thesis`).
pub fn parse_watchlist_csv(
    csv_text: &str,
    max_bytes: usize,
) -> Result<ValidatedWatchlist, IngestError> {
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

    const ALLOWED_HEADERS: &[&str] = &["symbol", "name", "sector", "priority", "notes", "thesis"];
    let mut issues = Vec::new();
    for header in &headers {
        if !ALLOWED_HEADERS.contains(&header.as_str()) {
            issues.push(ValidationIssue {
                field: header.clone(),
                row: Some(1),
                code: "unknown_column".to_string(),
                message: format!("unknown watchlist CSV column {header:?}"),
            });
        }
    }
    if !col_map.contains_key("symbol") {
        issues.push(ValidationIssue {
            field: "symbol".to_string(),
            row: Some(1),
            code: "missing_column".to_string(),
            message: "required watchlist CSV column 'symbol' is missing".to_string(),
        });
    }
    if col_map.contains_key("notes") && col_map.contains_key("thesis") {
        issues.push(ValidationIssue {
            field: "notes".to_string(),
            row: Some(1),
            code: "ambiguous_column".to_string(),
            message: "watchlist CSV must not declare both 'notes' and 'thesis'".to_string(),
        });
    }
    if !issues.is_empty() {
        return Err(IngestError::ValidationFailed { issues });
    }

    let get = |row: &[String], name: &str| -> Option<String> {
        col_map.get(name).map(|&idx| row[idx].clone())
    };

    let raw_rows = rows
        .iter()
        .enumerate()
        .map(|(idx, row)| RawWatchlistRow {
            symbol: get(row, "symbol").unwrap_or_default(),
            name: get(row, "name"),
            sector: get(row, "sector"),
            priority: get(row, "priority"),
            notes: get(row, "notes").or_else(|| get(row, "thesis")),
            row_index: idx + 2,
        })
        .collect();

    finalize_watchlist(raw_rows)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawWatchlistJson {
    symbols: Vec<RawWatchlistEntryJson>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawWatchlistEntryJson {
    SymbolOnly(String),
    Detailed(RawWatchlistObjectJson),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawWatchlistObjectJson {
    symbol: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    sector: Option<String>,
    #[serde(default)]
    priority: Option<String>,
    #[serde(default)]
    notes: Option<String>,
    #[serde(default)]
    thesis: Option<String>,
}

/// Parses and validates a watchlist JSON payload with closed-schema checking.
pub fn parse_watchlist_json(
    json_text: &str,
    max_bytes: usize,
) -> Result<ValidatedWatchlist, IngestError> {
    if json_text.len() > max_bytes {
        return Err(IngestError::PayloadTooLarge {
            max_bytes,
            actual_bytes: json_text.len(),
        });
    }

    let raw: RawWatchlistJson =
        serde_json::from_str(json_text).map_err(|error| IngestError::MalformedJson {
            message: error.to_string(),
        })?;

    let mut issues = Vec::new();
    let mut raw_rows = Vec::with_capacity(raw.symbols.len());

    for (idx, entry) in raw.symbols.into_iter().enumerate() {
        let row_num = idx + 1;
        match entry {
            RawWatchlistEntryJson::SymbolOnly(symbol) => {
                raw_rows.push(RawWatchlistRow {
                    symbol,
                    name: None,
                    sector: None,
                    priority: None,
                    notes: None,
                    row_index: row_num,
                });
            }
            RawWatchlistEntryJson::Detailed(obj) => {
                if obj.notes.is_some() && obj.thesis.is_some() {
                    issues.push(ValidationIssue {
                        field: format!("symbols[{idx}].notes"),
                        row: Some(row_num),
                        code: "ambiguous_field".to_string(),
                        message: "watchlist entry must not specify both 'notes' and 'thesis'"
                            .to_string(),
                    });
                    continue;
                }
                raw_rows.push(RawWatchlistRow {
                    symbol: obj.symbol,
                    name: obj.name,
                    sector: obj.sector,
                    priority: obj.priority,
                    notes: obj.notes.or(obj.thesis),
                    row_index: row_num,
                });
            }
        }
    }

    if !issues.is_empty() {
        return Err(IngestError::ValidationFailed { issues });
    }

    finalize_watchlist(raw_rows)
}

/// Reads and validates a watchlist CSV or JSON file from disk.
pub fn ingest_watchlist_file(
    path: &Path,
    options: &PortfolioIngestOptions,
) -> Result<ValidatedWatchlist, IngestError> {
    let format = PortfolioIngestFormat::from_path(path)?;
    let text = read_bounded_utf8_file(path, options.allowed_root.as_deref(), options.max_bytes)?;
    match format {
        PortfolioIngestFormat::Csv => parse_watchlist_csv(&text, options.max_bytes),
        PortfolioIngestFormat::Json => parse_watchlist_json(&text, options.max_bytes),
    }
}
