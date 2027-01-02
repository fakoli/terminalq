//! Bounded, XXE-safe pure-Rust parsers for SEC Form 4 insider XML, 13F-HR
//! institutional holdings XML, 8-K Item 2.02 / Exhibit 99.1 earnings releases,
//! and Form 10-K / 10-Q narrative section excerpts (PRD-12 R004).
//!
//! Security guarantees:
//! - `#![forbid(unsafe_code)]`, zero new external dependencies.
//! - Byte caps enforced before parsing ([`MAX_SEC_XML_BYTES`], [`MAX_SEC_HTML_BYTES`]).
//! - Strict XML mode rejects ALL `<!DOCTYPE`, `<!ENTITY`, `<!ATTLIST`,
//!   `<!ELEMENT`, and `<!NOTATION` declarations (zero XXE / billion-laughs risk),
//!   caps nesting depth ([`MAX_XML_DEPTH`]) and element count ([`MAX_XML_ELEMENTS`]),
//!   and decodes only predefined XML entities and bounded numeric char refs.
//! - HTML mode allows plain `<!DOCTYPE html>` without an internal `[` subset,
//!   rejects `<!ENTITY` / DTD subsets, strips `<script>`/`<style>`/`<noscript>`,
//!   and truncates excerpts safely on UTF-8 char boundaries.

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::adapters::sec_edgar::{validate_accession_number, validate_cik};

/// Maximum UTF-8 byte length accepted for Form 4 and 13F-HR XML documents (4 MiB).
pub const MAX_SEC_XML_BYTES: usize = 4 * 1024 * 1024;

/// Maximum UTF-8 byte length accepted for 8-K / 10-K / 10-Q HTML documents (16 MiB).
pub const MAX_SEC_HTML_BYTES: usize = 16 * 1024 * 1024;

/// Maximum XML element nesting depth allowed.
pub const MAX_XML_DEPTH: usize = 64;

/// Maximum total XML elements allowed per document.
pub const MAX_XML_ELEMENTS: usize = 100_000;

/// Maximum characters emitted in one extracted narrative section excerpt.
pub const MAX_SECTION_EXCERPT_CHARS: usize = 32_768;

/// Fail-closed errors returned by SEC filing XML/HTML extractors.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum SecFilingsError {
    #[error("SEC document ({byte_len} bytes) exceeds cap ({max_bytes} bytes)")]
    PayloadTooLarge { byte_len: usize, max_bytes: usize },

    #[error("unsafe XML/HTML construct rejected: {reason}")]
    UnsafeMarkup { reason: &'static str },

    #[error("XML nesting depth exceeded cap ({max_depth})")]
    DepthLimitExceeded { max_depth: usize },

    #[error("XML element count exceeded cap ({max_elements})")]
    ElementLimitExceeded { max_elements: usize },

    #[error("malformed SEC XML: {reason}")]
    MalformedXml { reason: &'static str },

    #[error("invalid SEC identifier ({field}): {reason}")]
    InvalidIdentifier {
        field: &'static str,
        reason: &'static str,
    },

    #[error("requested section `{section}` not found in filing")]
    SectionNotFound { section: String },
}

/// Minimal safe DOM node emitted by [`parse_safe_xml`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XmlElement {
    pub local_name: String,
    pub text: String,
    pub attributes: Vec<(String, String)>,
    pub children: Vec<XmlElement>,
}

impl XmlElement {
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attributes
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn child(&self, name: &str) -> Option<&XmlElement> {
        self.children
            .iter()
            .find(|c| c.local_name.eq_ignore_ascii_case(name))
    }

    pub fn children_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a XmlElement> {
        self.children
            .iter()
            .filter(move |c| c.local_name.eq_ignore_ascii_case(name))
    }

    pub fn child_text(&self, name: &str) -> Option<String> {
        self.child(name)
            .map(|c| c.text.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    /// Reads SEC Form 4's nested `<tag><value>...</value></tag>` or direct text.
    pub fn form4_value(&self, name: &str) -> Option<String> {
        let el = self.child(name)?;
        if let Some(val) = el.child_text("value") {
            Some(val)
        } else {
            let t = el.text.trim();
            if t.is_empty() {
                None
            } else {
                Some(t.to_string())
            }
        }
    }
}

/// Parses an XML document strictly without DTD or custom entity expansion.
pub(crate) fn parse_safe_xml(
    raw_xml: &str,
    max_bytes: usize,
) -> Result<XmlElement, SecFilingsError> {
    if raw_xml.len() > max_bytes {
        return Err(SecFilingsError::PayloadTooLarge {
            byte_len: raw_xml.len(),
            max_bytes,
        });
    }
    let input = raw_xml.strip_prefix('\u{feff}').unwrap_or(raw_xml);
    let mut pos = 0usize;
    let bytes = input.as_bytes();
    let mut stack: Vec<XmlElement> = Vec::new();
    let mut root: Option<XmlElement> = None;
    let mut element_count = 0usize;

    while pos < bytes.len() {
        let Some(lt_rel) = input[pos..].find('<') else {
            let tail = &input[pos..];
            if let Some(top) = stack.last_mut() {
                top.text.push_str(&decode_xml_entities(tail)?);
            } else if !tail.trim().is_empty() {
                return Err(SecFilingsError::MalformedXml {
                    reason: "unexpected text outside root element",
                });
            }
            break;
        };

        let text_chunk = &input[pos..pos + lt_rel];
        if !text_chunk.is_empty() {
            if let Some(top) = stack.last_mut() {
                top.text.push_str(&decode_xml_entities(text_chunk)?);
            } else if !text_chunk.trim().is_empty() {
                return Err(SecFilingsError::MalformedXml {
                    reason: "unexpected text outside root element",
                });
            }
        }
        pos += lt_rel;

        if input[pos..].starts_with("<!--") {
            let Some(end_rel) = input[pos + 4..].find("-->") else {
                return Err(SecFilingsError::MalformedXml {
                    reason: "unterminated XML comment",
                });
            };
            pos += 4 + end_rel + 3;
            continue;
        }
        if input[pos..].starts_with("<![CDATA[") {
            let Some(end_rel) = input[pos + 9..].find("]]>") else {
                return Err(SecFilingsError::MalformedXml {
                    reason: "unterminated CDATA section",
                });
            };
            let data = &input[pos + 9..pos + 9 + end_rel];
            if let Some(top) = stack.last_mut() {
                top.text.push_str(data);
            }
            pos += 9 + end_rel + 3;
            continue;
        }
        if input[pos..].starts_with("<?") {
            let Some(end_rel) = input[pos + 2..].find("?>") else {
                return Err(SecFilingsError::MalformedXml {
                    reason: "unterminated processing instruction",
                });
            };
            pos += 2 + end_rel + 2;
            continue;
        }
        if input[pos..].starts_with("<!") {
            // Reject ALL DTD/entity/attlist/element/notation declarations fail-closed.
            return Err(SecFilingsError::UnsafeMarkup {
                reason: "DTD and entity declarations are forbidden in XML",
            });
        }
        if input[pos..].starts_with("</") {
            let Some(gt_rel) = input[pos + 2..].find('>') else {
                return Err(SecFilingsError::MalformedXml {
                    reason: "unterminated closing tag",
                });
            };
            let raw_name = input[pos + 2..pos + 2 + gt_rel].trim();
            let local_name = local_xml_name(raw_name);
            let Some(finished) = stack.pop() else {
                return Err(SecFilingsError::MalformedXml {
                    reason: "unexpected closing tag",
                });
            };
            if finished.local_name != local_name {
                return Err(SecFilingsError::MalformedXml {
                    reason: "mismatched XML closing tag",
                });
            }
            if let Some(parent) = stack.last_mut() {
                parent.children.push(finished);
            } else {
                if root.is_some() {
                    return Err(SecFilingsError::MalformedXml {
                        reason: "multiple root elements",
                    });
                }
                root = Some(finished);
            }
            pos += 2 + gt_rel + 1;
            continue;
        }

        // Opening or self-closing tag (respecting quoted attribute values).
        let gt_rel = find_tag_end(&input[pos + 1..]).ok_or(SecFilingsError::MalformedXml {
            reason: "unterminated opening tag",
        })?;
        let tag_body = &input[pos + 1..pos + 1 + gt_rel];
        pos += 1 + gt_rel + 1;

        let (trimmed, self_closing) = if let Some(stripped) = tag_body.trim_end().strip_suffix('/')
        {
            (stripped.trim(), true)
        } else {
            (tag_body.trim(), false)
        };
        if trimmed.is_empty() {
            return Err(SecFilingsError::MalformedXml {
                reason: "empty XML tag name",
            });
        }
        let name_end = trimmed
            .find(|c: char| c.is_ascii_whitespace())
            .unwrap_or(trimmed.len());
        let raw_name = &trimmed[..name_end];
        let local_name = local_xml_name(raw_name).to_string();
        if local_name.is_empty() {
            return Err(SecFilingsError::MalformedXml {
                reason: "invalid XML tag name",
            });
        }

        element_count += 1;
        if element_count > MAX_XML_ELEMENTS {
            return Err(SecFilingsError::ElementLimitExceeded {
                max_elements: MAX_XML_ELEMENTS,
            });
        }

        let attributes = parse_xml_attributes(&trimmed[name_end..])?;
        let elem = XmlElement {
            local_name,
            text: String::new(),
            attributes,
            children: Vec::new(),
        };
        if self_closing {
            if let Some(parent) = stack.last_mut() {
                parent.children.push(elem);
            } else {
                if root.is_some() {
                    return Err(SecFilingsError::MalformedXml {
                        reason: "multiple root elements",
                    });
                }
                root = Some(elem);
            }
        } else {
            if stack.len() + 1 > MAX_XML_DEPTH {
                return Err(SecFilingsError::DepthLimitExceeded {
                    max_depth: MAX_XML_DEPTH,
                });
            }
            stack.push(elem);
        }
    }

    if !stack.is_empty() {
        return Err(SecFilingsError::MalformedXml {
            reason: "unclosed XML element(s)",
        });
    }
    root.ok_or(SecFilingsError::MalformedXml {
        reason: "empty XML document",
    })
}

fn parse_xml_attributes(raw: &str) -> Result<Vec<(String, String)>, SecFilingsError> {
    let mut attrs = Vec::new();
    let bytes = raw.as_bytes();
    let mut idx = 0usize;
    while idx < bytes.len() {
        while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
            idx += 1;
        }
        if idx >= bytes.len() {
            break;
        }
        let name_start = idx;
        while idx < bytes.len() && !bytes[idx].is_ascii_whitespace() && bytes[idx] != b'=' {
            idx += 1;
        }
        let attr_name = &raw[name_start..idx];
        while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
            idx += 1;
        }
        if idx >= bytes.len() || bytes[idx] != b'=' {
            return Err(SecFilingsError::MalformedXml {
                reason: "expected '=' in XML attribute",
            });
        }
        idx += 1;
        while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
            idx += 1;
        }
        if idx >= bytes.len() || (bytes[idx] != b'"' && bytes[idx] != b'\'') {
            return Err(SecFilingsError::MalformedXml {
                reason: "expected quoted XML attribute value",
            });
        }
        let quote = bytes[idx];
        idx += 1;
        let val_start = idx;
        while idx < bytes.len() && bytes[idx] != quote {
            idx += 1;
        }
        if idx >= bytes.len() {
            return Err(SecFilingsError::MalformedXml {
                reason: "unterminated XML attribute value",
            });
        }
        let decoded = decode_xml_entities(&raw[val_start..idx])?;
        attrs.push((local_xml_name(attr_name).to_string(), decoded));
        idx += 1;
    }
    Ok(attrs)
}

fn find_tag_end(s: &str) -> Option<usize> {
    let mut quote: Option<u8> = None;
    for (idx, b) in s.bytes().enumerate() {
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if b == b'"' || b == b'\'' => quote = Some(b),
            None if b == b'>' => return Some(idx),
            None => {}
        }
    }
    None
}

fn local_xml_name(raw: &str) -> &str {
    match raw.rsplit_once(':') {
        Some((_, local)) => local,
        None => raw,
    }
}

pub(crate) fn decode_xml_entities(input: &str) -> Result<String, SecFilingsError> {
    if !input.contains('&') {
        return Ok(input.to_string());
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let Some(semi) = after.find(';') else {
            return Err(SecFilingsError::MalformedXml {
                reason: "unterminated XML entity reference",
            });
        };
        let entity = &after[..semi];
        match entity {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            num if num.starts_with('#') => {
                let code =
                    if let Some(hex) = num.strip_prefix("#x").or_else(|| num.strip_prefix("#X")) {
                        u32::from_str_radix(hex, 16).ok()
                    } else {
                        num[1..].parse::<u32>().ok()
                    };
                let ch = code.and_then(char::from_u32).filter(|&c| c != '\0').ok_or(
                    SecFilingsError::MalformedXml {
                        reason: "invalid numeric XML character reference",
                    },
                )?;
                out.push(ch);
            }
            _ => {
                return Err(SecFilingsError::UnsafeMarkup {
                    reason: "custom or external XML entity expansion is forbidden",
                });
            }
        }
        rest = &after[semi + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// Reporting owner relationship flags from a Form 4 filing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Form4Owner {
    pub cik: Option<String>,
    pub name: String,
    pub is_director: bool,
    pub is_officer: bool,
    pub is_ten_percent_owner: bool,
    pub officer_title: Option<String>,
}

/// One non-derivative or derivative insider transaction from a Form 4 filing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Form4Transaction {
    pub is_derivative: bool,
    pub security_title: String,
    pub transaction_date: Option<String>,
    pub transaction_code: Option<String>,
    pub acquired_disposed_code: Option<String>,
    pub shares: Option<f64>,
    pub price_per_share: Option<f64>,
    pub shares_owned_following: Option<f64>,
    pub direct_or_indirect: Option<String>,
}

/// Normalized SEC Form 4 insider trading report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Form4Report {
    pub accession_number: String,
    pub issuer_cik: Option<String>,
    pub issuer_name: Option<String>,
    pub issuer_trading_symbol: Option<String>,
    pub period_of_report: Option<String>,
    pub owners: Vec<Form4Owner>,
    pub transactions: Vec<Form4Transaction>,
}

/// Parses an SEC Form 4 ownership XML document safely (zero XXE).
pub fn parse_form4_xml(
    raw_xml: &str,
    accession_number: &str,
) -> Result<Form4Report, SecFilingsError> {
    let accn = validate_accession_number(accession_number).map_err(|_| {
        SecFilingsError::InvalidIdentifier {
            field: "accession_number",
            reason: "must match SEC accession format",
        }
    })?;
    let root = parse_safe_xml(raw_xml, MAX_SEC_XML_BYTES)?;
    if !root.local_name.eq_ignore_ascii_case("ownershipDocument") {
        return Err(SecFilingsError::MalformedXml {
            reason: "expected Form 4 <ownershipDocument> root element",
        });
    }

    let period_of_report = root.child_text("periodOfReport");
    let issuer = root.child("issuer");
    let issuer_cik = issuer
        .and_then(|i| i.child_text("issuerCik"))
        .and_then(|raw| validate_cik(&format!("{:0>10}", raw.trim())).ok());
    let issuer_name = issuer.and_then(|i| i.child_text("issuerName"));
    let issuer_trading_symbol = issuer.and_then(|i| i.child_text("issuerTradingSymbol"));

    let mut owners = Vec::new();
    for owner_el in root.children_named("reportingOwner") {
        let id = owner_el.child("reportingOwnerId");
        let rel = owner_el.child("reportingOwnerRelationship");
        let cik = id
            .and_then(|x| x.child_text("rptOwnerCik"))
            .and_then(|raw| validate_cik(&format!("{:0>10}", raw.trim())).ok());
        let name = id
            .and_then(|x| x.child_text("rptOwnerName"))
            .unwrap_or_else(|| "Unknown".to_string());
        owners.push(Form4Owner {
            cik,
            name,
            is_director: rel
                .and_then(|r| r.child_text("isDirector"))
                .is_some_and(|v| parse_xml_bool(&v)),
            is_officer: rel
                .and_then(|r| r.child_text("isOfficer"))
                .is_some_and(|v| parse_xml_bool(&v)),
            is_ten_percent_owner: rel
                .and_then(|r| r.child_text("isTenPercentOwner"))
                .is_some_and(|v| parse_xml_bool(&v)),
            officer_title: rel.and_then(|r| r.child_text("officerTitle")),
        });
    }

    let mut transactions = Vec::new();
    if let Some(table) = root.child("nonDerivativeTable") {
        for tx in table.children_named("nonDerivativeTransaction") {
            transactions.push(parse_form4_tx(tx, false));
        }
    }
    if let Some(table) = root.child("derivativeTable") {
        for tx in table.children_named("derivativeTransaction") {
            transactions.push(parse_form4_tx(tx, true));
        }
    }

    Ok(Form4Report {
        accession_number: accn,
        issuer_cik,
        issuer_name,
        issuer_trading_symbol,
        period_of_report,
        owners,
        transactions,
    })
}

fn parse_form4_tx(tx: &XmlElement, is_derivative: bool) -> Form4Transaction {
    let security_title = tx
        .form4_value("securityTitle")
        .unwrap_or_else(|| "Unknown security".to_string());
    let transaction_date = tx.form4_value("transactionDate");
    let coding = tx.child("transactionCoding");
    let transaction_code = coding.and_then(|c| c.child_text("transactionCode"));
    let amounts = tx.child("transactionAmounts");
    let shares = amounts
        .and_then(|a| a.form4_value("transactionShares"))
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|v| v.is_finite());
    let price_per_share = amounts
        .and_then(|a| a.form4_value("transactionPricePerShare"))
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|v| v.is_finite());
    let acquired_disposed_code =
        amounts.and_then(|a| a.form4_value("transactionAcquiredDisposedCode"));
    let post = tx.child("postTransactionAmounts");
    let shares_owned_following = post
        .and_then(|p| p.form4_value("sharesOwnedFollowingTransaction"))
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|v| v.is_finite());
    let direct_or_indirect = tx
        .child("ownershipNature")
        .and_then(|n| n.form4_value("directOrIndirectOwnership"));

    Form4Transaction {
        is_derivative,
        security_title,
        transaction_date,
        transaction_code,
        acquired_disposed_code,
        shares,
        price_per_share,
        shares_owned_following,
        direct_or_indirect,
    }
}

fn parse_xml_bool(raw: &str) -> bool {
    matches!(raw.trim().to_ascii_lowercase().as_str(), "1" | "true")
}

/// One institutional holding row from a Form 13F-HR information table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Form13FHolding {
    pub name_of_issuer: String,
    pub title_of_class: String,
    pub cusip: String,
    pub value: u64,
    pub ssh_prnamt: u64,
    pub ssh_prnamt_type: String,
    pub put_call: Option<String>,
    pub investment_discretion: Option<String>,
    pub other_manager: Option<String>,
    pub voting_sole: u64,
    pub voting_shared: u64,
    pub voting_none: u64,
}

/// Normalized SEC Form 13F-HR institutional holdings report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Form13FReport {
    pub accession_number: String,
    pub filing_date: String,
    pub is_amendment: bool,
    pub amendment_type: Option<String>,
    pub holdings: Vec<Form13FHolding>,
}

/// Parses an SEC Form 13F-HR information table XML document safely (zero XXE).
pub fn parse_13f_info_table_xml(
    raw_xml: &str,
    accession_number: &str,
    filing_date: &str,
    is_amendment: bool,
    amendment_type: Option<&str>,
) -> Result<Form13FReport, SecFilingsError> {
    let accn = validate_accession_number(accession_number).map_err(|_| {
        SecFilingsError::InvalidIdentifier {
            field: "accession_number",
            reason: "must match SEC accession format",
        }
    })?;
    NaiveDate::parse_from_str(filing_date.trim(), "%Y-%m-%d").map_err(|_| {
        SecFilingsError::InvalidIdentifier {
            field: "filing_date",
            reason: "must be YYYY-MM-DD",
        }
    })?;
    let root = parse_safe_xml(raw_xml, MAX_SEC_XML_BYTES)?;
    if !root.local_name.eq_ignore_ascii_case("informationTable") {
        return Err(SecFilingsError::MalformedXml {
            reason: "expected 13F-HR <informationTable> root element",
        });
    }

    let mut holdings = Vec::new();
    for row in root.children_named("infoTable") {
        let cusip_raw = row
            .child_text("cusip")
            .ok_or(SecFilingsError::MalformedXml {
                reason: "13F-HR <infoTable> missing <cusip>",
            })?;
        let cusip = cusip_raw.trim().to_ascii_uppercase();
        if cusip.len() != 9 || !cusip.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Err(SecFilingsError::InvalidIdentifier {
                field: "cusip",
                reason: "CUSIP must be 9 ASCII alphanumeric characters",
            });
        }
        let value = row
            .child_text("value")
            .and_then(|v| v.parse::<u64>().ok())
            .ok_or(SecFilingsError::MalformedXml {
                reason: "13F-HR <infoTable> missing valid <value>",
            })?;
        let shrs = row
            .child("shrsOrPrnAmt")
            .ok_or(SecFilingsError::MalformedXml {
                reason: "13F-HR <infoTable> missing <shrsOrPrnAmt>",
            })?;
        let ssh_prnamt = shrs
            .child_text("sshPrnamt")
            .and_then(|v| v.parse::<u64>().ok())
            .ok_or(SecFilingsError::MalformedXml {
                reason: "13F-HR <infoTable> missing valid <sshPrnamt>",
            })?;
        let ssh_prnamt_type = shrs
            .child_text("sshPrnamtType")
            .unwrap_or_else(|| "SH".to_string());
        let voting = row.child("votingAuthority");
        let voting_sole =
            parse_optional_voting_u64(voting, "Sole", "13F-HR <votingAuthority> invalid <Sole>")?;
        let voting_shared = parse_optional_voting_u64(
            voting,
            "Shared",
            "13F-HR <votingAuthority> invalid <Shared>",
        )?;
        let voting_none =
            parse_optional_voting_u64(voting, "None", "13F-HR <votingAuthority> invalid <None>")?;

        holdings.push(Form13FHolding {
            name_of_issuer: row
                .child_text("nameOfIssuer")
                .unwrap_or_else(|| "Unknown".to_string()),
            title_of_class: row
                .child_text("titleOfClass")
                .unwrap_or_else(|| "Unknown".to_string()),
            cusip,
            value,
            ssh_prnamt,
            ssh_prnamt_type,
            put_call: row.child_text("putCall"),
            investment_discretion: row.child_text("investmentDiscretion"),
            other_manager: row.child_text("otherManager"),
            voting_sole,
            voting_shared,
            voting_none,
        });
    }

    Ok(Form13FReport {
        accession_number: accn,
        filing_date: filing_date.trim().to_string(),
        is_amendment,
        amendment_type: amendment_type
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        holdings,
    })
}

fn parse_optional_voting_u64(
    voting: Option<&XmlElement>,
    field: &str,
    err_reason: &'static str,
) -> Result<u64, SecFilingsError> {
    let Some(node) = voting.and_then(|v| v.child(field)) else {
        return Ok(0);
    };
    node.text
        .trim()
        .parse::<u64>()
        .map_err(|_| SecFilingsError::MalformedXml { reason: err_reason })
}

fn validate_filing_date(filing_date: &str) -> Result<String, SecFilingsError> {
    let trimmed = filing_date.trim();
    NaiveDate::parse_from_str(trimmed, "%Y-%m-%d").map_err(|_| {
        SecFilingsError::InvalidIdentifier {
            field: "filing_date",
            reason: "must be YYYY-MM-DD",
        }
    })?;
    Ok(trimmed.to_string())
}

/// Supported SEC narrative filing sections preserving distinct per-form numbering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecNarrativeSection {
    Form8KItem202,
    Form8KExhibit991,
    Form10KItem1ARiskFactors,
    Form10KItem7Mdna,
    Form10QItem2Mdna,
    Form10QItem1ARiskFactors,
}

impl SecNarrativeSection {
    pub const fn form(self) -> &'static str {
        match self {
            Self::Form8KItem202 | Self::Form8KExhibit991 => "8-K",
            Self::Form10KItem1ARiskFactors | Self::Form10KItem7Mdna => "10-K",
            Self::Form10QItem2Mdna | Self::Form10QItem1ARiskFactors => "10-Q",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Form8KItem202 => "8-K Item 2.02 (Results of Operations)",
            Self::Form8KExhibit991 => "8-K Exhibit 99.1 (Earnings Release)",
            Self::Form10KItem1ARiskFactors => "10-K Part I, Item 1A (Risk Factors)",
            Self::Form10KItem7Mdna => "10-K Part II, Item 7 (MD&A)",
            Self::Form10QItem2Mdna => "10-Q Part I, Item 2 (MD&A)",
            Self::Form10QItem1ARiskFactors => "10-Q Part II, Item 1A (Risk Factors)",
        }
    }
}

/// Bounded narrative section excerpt retaining exact SEC provenance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractedFilingExcerpt {
    pub accession_number: String,
    pub form: String,
    pub filing_date: String,
    pub section: SecNarrativeSection,
    pub section_label: String,
    pub excerpt: String,
    pub char_len: usize,
    pub truncated: bool,
}

/// Safely extracts plain normalized text from SEC HTML while rejecting DTD
/// internal subsets and entity declarations.
pub(crate) fn strip_html_safe(raw_html: &str, max_bytes: usize) -> Result<String, SecFilingsError> {
    if raw_html.len() > max_bytes {
        return Err(SecFilingsError::PayloadTooLarge {
            byte_len: raw_html.len(),
            max_bytes,
        });
    }
    let lower = raw_html.to_ascii_lowercase();
    if lower.contains("<!entity")
        || lower.contains("<!attlist")
        || lower.contains("<!element")
        || lower.contains("<!notation")
    {
        return Err(SecFilingsError::UnsafeMarkup {
            reason: "DTD entity/element declarations are forbidden in HTML",
        });
    }
    for (dt_idx, _) in lower.match_indices("<!doctype") {
        let rest = &raw_html[dt_idx..];
        let gt_idx = rest.find('>').ok_or(SecFilingsError::UnsafeMarkup {
            reason: "unterminated <!DOCTYPE> declaration",
        })?;
        if rest[..gt_idx].contains('[') {
            return Err(SecFilingsError::UnsafeMarkup {
                reason: "internal DTD subset forbidden inside <!DOCTYPE>",
            });
        }
    }

    let mut out = String::with_capacity(raw_html.len().min(65_536));
    let mut pos = 0usize;
    let bytes = raw_html.as_bytes();
    let mut skip_until_tag: Option<&'static str> = None;

    while pos < bytes.len() {
        if let Some(close_name) = skip_until_tag {
            let needle = format!("</{close_name}");
            let mut search_pos = pos;
            let mut closed_end = None;
            while let Some(found_rel) = lower[search_pos..].find(&needle) {
                let after_start = search_pos + found_rel;
                let boundary_pos = after_start + needle.len();
                let next_byte = bytes.get(boundary_pos).copied();
                let is_boundary = matches!(next_byte, Some(b'>' | b'/'))
                    || next_byte.is_some_and(|b| b.is_ascii_whitespace());
                if is_boundary {
                    let Some(gt_rel) = raw_html[boundary_pos..].find('>') else {
                        closed_end = None;
                        break;
                    };
                    closed_end = Some(boundary_pos + gt_rel + 1);
                    break;
                }
                search_pos = boundary_pos;
            }
            match closed_end {
                Some(next_pos) => {
                    pos = next_pos;
                    skip_until_tag = None;
                    continue;
                }
                None => break,
            }
        }

        let Some(lt_rel) = raw_html[pos..].find('<') else {
            append_html_text(&mut out, &raw_html[pos..]);
            break;
        };
        if lt_rel > 0 {
            append_html_text(&mut out, &raw_html[pos..pos + lt_rel]);
        }
        pos += lt_rel;

        if raw_html[pos..].starts_with("<!--") {
            let Some(end_rel) = raw_html[pos + 4..].find("-->") else {
                break;
            };
            pos += 4 + end_rel + 3;
            continue;
        }
        let Some(gt_rel) = find_tag_end(&raw_html[pos + 1..]) else {
            break;
        };
        let tag_inner = raw_html[pos + 1..pos + 1 + gt_rel].trim();
        let tag_lower = tag_inner.to_ascii_lowercase();
        pos += 1 + gt_rel + 1;

        let tag_name = tag_lower
            .split(|c: char| c.is_ascii_whitespace() || c == '/')
            .next()
            .unwrap_or("");
        if matches!(tag_name, "script" | "style" | "noscript") && !tag_lower.ends_with('/') {
            skip_until_tag = Some(match tag_name {
                "script" => "script",
                "style" => "style",
                _ => "noscript",
            });
        } else if is_block_boundary_tag(&tag_lower) && !out.ends_with('\n') && !out.is_empty() {
            out.push('\n');
        }
    }

    Ok(normalize_lines(&out))
}

fn is_block_boundary_tag(tag_lower: &str) -> bool {
    let name = tag_lower
        .trim_start_matches('/')
        .split(|c: char| c.is_ascii_whitespace() || c == '/')
        .next()
        .unwrap_or("");
    matches!(
        name,
        "p" | "div" | "br" | "tr" | "li" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "section"
    )
}

fn append_html_text(out: &mut String, chunk: &str) {
    let mut rest = chunk;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        if let Some(semi) = after.as_bytes().iter().take(13).position(|&b| b == b';') {
            let ent = &after[..semi];
            match ent {
                "amp" => out.push('&'),
                "lt" => out.push('<'),
                "gt" => out.push('>'),
                "quot" => out.push('"'),
                "apos" | "#39" => out.push('\''),
                "nbsp" | "#160" => out.push(' '),
                num if num.starts_with('#') => {
                    let code = if let Some(hex) =
                        num.strip_prefix("#x").or_else(|| num.strip_prefix("#X"))
                    {
                        u32::from_str_radix(hex, 16).ok()
                    } else {
                        num[1..].parse::<u32>().ok()
                    };
                    if let Some(ch) = code.and_then(char::from_u32).filter(|&c| c != '\0') {
                        out.push(ch);
                    }
                }
                _ => {
                    out.push('&');
                    out.push_str(ent);
                    out.push(';');
                }
            }
            rest = &after[semi + 1..];
        } else {
            out.push('&');
            rest = after;
        }
    }
    out.push_str(rest);
}

fn normalize_lines(raw: &str) -> String {
    let mut lines = Vec::new();
    for line in raw.lines() {
        let collapsed = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if !collapsed.is_empty() {
            lines.push(collapsed);
        }
    }
    lines.join("\n")
}

/// Extracts Form 8-K Item 2.02 (Results of Operations) text safely.
pub fn extract_8k_item_202(
    raw_html: &str,
    accession_number: &str,
    filing_date: &str,
    max_chars: usize,
) -> Result<ExtractedFilingExcerpt, SecFilingsError> {
    extract_section_from_html(
        raw_html,
        accession_number,
        filing_date,
        SecNarrativeSection::Form8KItem202,
        &["item 2.02"],
        &[
            "item 9.01",
            "item 5.02",
            "item 7.01",
            "item 8.01",
            "signatures",
        ],
        max_chars,
    )
}

/// Extracts Form 8-K Exhibit 99.1 earnings release body safely.
pub fn extract_exhibit_99_1(
    raw_html: &str,
    accession_number: &str,
    filing_date: &str,
    max_chars: usize,
) -> Result<ExtractedFilingExcerpt, SecFilingsError> {
    let accn = validate_accession_number(accession_number).map_err(|_| {
        SecFilingsError::InvalidIdentifier {
            field: "accession_number",
            reason: "must match SEC accession format",
        }
    })?;
    let validated_date = validate_filing_date(filing_date)?;
    let text = strip_html_safe(raw_html, MAX_SEC_HTML_BYTES)?;
    if text.trim().is_empty() {
        return Err(SecFilingsError::SectionNotFound {
            section: SecNarrativeSection::Form8KExhibit991.label().to_string(),
        });
    }
    let (excerpt, truncated) = truncate_utf8_chars(&text, max_chars.min(MAX_SECTION_EXCERPT_CHARS));
    let char_len = excerpt.chars().count();
    Ok(ExtractedFilingExcerpt {
        accession_number: accn,
        form: SecNarrativeSection::Form8KExhibit991.form().to_string(),
        filing_date: validated_date,
        section: SecNarrativeSection::Form8KExhibit991,
        section_label: SecNarrativeSection::Form8KExhibit991.label().to_string(),
        excerpt,
        char_len,
        truncated,
    })
}

/// Extracts distinct Form 10-K or Form 10-Q narrative sections safely, skipping
/// Table-of-Contents matches when a substantial body section appears later.
pub fn extract_10k_10q_section(
    raw_html: &str,
    accession_number: &str,
    filing_date: &str,
    section: SecNarrativeSection,
    max_chars: usize,
) -> Result<ExtractedFilingExcerpt, SecFilingsError> {
    match section {
        SecNarrativeSection::Form10KItem1ARiskFactors => extract_section_from_html(
            raw_html,
            accession_number,
            filing_date,
            section,
            &["item 1a. risk factors", "item 1a risk factors", "item 1a."],
            &["item 1b.", "item 1c.", "item 2."],
            max_chars,
        ),
        SecNarrativeSection::Form10KItem7Mdna => extract_section_from_html(
            raw_html,
            accession_number,
            filing_date,
            section,
            &["item 7. management", "item 7 management", "item 7."],
            &["item 7a.", "item 8."],
            max_chars,
        ),
        SecNarrativeSection::Form10QItem2Mdna => extract_section_from_html(
            raw_html,
            accession_number,
            filing_date,
            section,
            &["item 2. management", "item 2 management", "item 2."],
            &["item 3.", "item 4.", "part ii"],
            max_chars,
        ),
        SecNarrativeSection::Form10QItem1ARiskFactors => extract_section_from_html(
            raw_html,
            accession_number,
            filing_date,
            section,
            &["item 1a. risk factors", "item 1a risk factors", "item 1a."],
            &["item 2.", "item 3.", "item 5.", "item 6.", "signatures"],
            max_chars,
        ),
        SecNarrativeSection::Form8KItem202 => {
            extract_8k_item_202(raw_html, accession_number, filing_date, max_chars)
        }
        SecNarrativeSection::Form8KExhibit991 => {
            extract_exhibit_99_1(raw_html, accession_number, filing_date, max_chars)
        }
    }
}

const SUBSTANTIVE_MIN_CHARS: usize = 120;

fn detect_part_heading(lower_line: &str) -> Option<u8> {
    if let Some(rest) = lower_line.strip_prefix("part ii") {
        let boundary = rest
            .chars()
            .next()
            .is_none_or(|c| !c.is_ascii_alphanumeric());
        if boundary && !lower_line.contains("part i,") {
            return Some(2);
        }
    }
    if let Some(rest) = lower_line.strip_prefix("part i") {
        let boundary = rest
            .chars()
            .next()
            .is_none_or(|c| !c.is_ascii_alphanumeric());
        if boundary {
            return Some(1);
        }
    }
    None
}

fn push_bounded_chars(buf: &mut String, text: &str, count: &mut usize, cap: usize) {
    if *count >= cap {
        return;
    }
    let remaining = cap - *count;
    let mut iter = text.char_indices();
    if let Some((byte_idx, _)) = iter.nth(remaining) {
        buf.push_str(&text[..byte_idx]);
        *count = cap;
    } else {
        buf.push_str(text);
        *count += text.chars().count();
    }
}

fn extract_section_from_html(
    raw_html: &str,
    accession_number: &str,
    filing_date: &str,
    section: SecNarrativeSection,
    start_markers: &[&str],
    end_markers: &[&str],
    max_chars: usize,
) -> Result<ExtractedFilingExcerpt, SecFilingsError> {
    let accn = validate_accession_number(accession_number).map_err(|_| {
        SecFilingsError::InvalidIdentifier {
            field: "accession_number",
            reason: "must match SEC accession format",
        }
    })?;
    let validated_date = validate_filing_date(filing_date)?;
    let text = strip_html_safe(raw_html, MAX_SEC_HTML_BYTES)?;
    let all_lines: Vec<&str> = text.lines().collect();

    // Identify the last standalone Part II heading so Form 10-Q disambiguation
    // does not anchor on the Table of Contents entry when a body Part II exists.
    let last_part_ii_idx = all_lines
        .iter()
        .rposition(|l| detect_part_heading(&l.to_ascii_lowercase()) == Some(2));

    let limit = max_chars.min(MAX_SECTION_EXCERPT_CHARS);
    // Collect at least SUBSTANTIVE_MIN_CHARS (and limit + 1 when limit is larger)
    // so small max_chars values still skip TOC matches and truncation is exact.
    let collect_cap = limit.saturating_add(1).max(SUBSTANTIVE_MIN_CHARS);

    let mut current_part: Option<u8> = None;
    let mut chosen: Option<String> = None;
    let mut fallback: Option<String> = None;

    for (idx, line) in all_lines.iter().enumerate() {
        let lower_line = line.to_ascii_lowercase();
        if let Some(part) = detect_part_heading(&lower_line) {
            current_part = Some(part);
        }
        let skip_for_part = match section {
            SecNarrativeSection::Form10QItem2Mdna => {
                current_part == Some(2)
                    && !(last_part_ii_idx.is_some_and(|p2| idx < p2)
                        && lower_line.contains("management"))
            }
            SecNarrativeSection::Form10QItem1ARiskFactors => current_part == Some(1),
            _ => false,
        };
        if skip_for_part || !start_markers.iter().any(|m| lower_line.starts_with(m)) {
            continue;
        }

        let mut buf = String::with_capacity(collect_cap.min(4096));
        let mut char_count = 0usize;
        push_bounded_chars(&mut buf, line, &mut char_count, collect_cap);

        for next_line in all_lines.iter().skip(idx + 1) {
            if char_count >= collect_cap {
                break;
            }
            let nl = next_line.to_ascii_lowercase();
            let hit_end = end_markers.iter().any(|em| {
                if *em == "part ii" {
                    detect_part_heading(&nl) == Some(2)
                } else {
                    nl.starts_with(em)
                }
            });
            if hit_end {
                break;
            }
            buf.push('\n');
            char_count += 1;
            push_bounded_chars(&mut buf, next_line, &mut char_count, collect_cap);
        }

        if char_count >= SUBSTANTIVE_MIN_CHARS {
            chosen = Some(buf);
            break;
        }
        fallback = Some(buf);
    }

    let selected = chosen
        .or(fallback)
        .ok_or_else(|| SecFilingsError::SectionNotFound {
            section: section.label().to_string(),
        })?;

    let (excerpt, truncated) = truncate_utf8_chars(&selected, limit);
    let char_len = excerpt.chars().count();

    Ok(ExtractedFilingExcerpt {
        accession_number: accn,
        form: section.form().to_string(),
        filing_date: validated_date,
        section,
        section_label: section.label().to_string(),
        excerpt,
        char_len,
        truncated,
    })
}

fn truncate_utf8_chars(text: &str, max_chars: usize) -> (String, bool) {
    if max_chars == 0 {
        return (String::new(), !text.is_empty());
    }
    let mut iter = text.char_indices();
    if let Some((byte_idx, _)) = iter.nth(max_chars) {
        (text[..byte_idx].to_string(), true)
    } else {
        (text.to_string(), false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xxe_billion_laughs_depth_and_oversize_inputs_fail_closed() {
        let xxe = r#"<?xml version="1.0"?>
<!DOCTYPE foo [<!ENTITY xxe SYSTEM "file:///etc/passwd">]>
<ownershipDocument>&xxe;</ownershipDocument>"#;
        assert!(matches!(
            parse_form4_xml(xxe, "0000320193-26-000012"),
            Err(SecFilingsError::UnsafeMarkup { .. })
        ));

        let custom_ent = r#"<ownershipDocument><issuer><issuerName>&secret;</issuerName></issuer></ownershipDocument>"#;
        assert!(matches!(
            parse_form4_xml(custom_ent, "0000320193-26-000012"),
            Err(SecFilingsError::UnsafeMarkup { .. })
        ));

        let deep = format!(
            "{}{}",
            "<a>".repeat(MAX_XML_DEPTH + 2),
            "</a>".repeat(MAX_XML_DEPTH + 2)
        );
        assert!(matches!(
            parse_safe_xml(&deep, MAX_SEC_XML_BYTES),
            Err(SecFilingsError::DepthLimitExceeded { .. })
        ));

        assert!(matches!(
            parse_safe_xml("<a/>", 2),
            Err(SecFilingsError::PayloadTooLarge { .. })
        ));

        let html_dtd = r#"<!DOCTYPE html [<!ENTITY x "boom">]><html><body>hi</body></html>"#;
        assert!(matches!(
            strip_html_safe(html_dtd, MAX_SEC_HTML_BYTES),
            Err(SecFilingsError::UnsafeMarkup { .. })
        ));
    }

    #[test]
    fn form4_parses_non_derivative_and_derivative_transactions() {
        let xml = r#"<?xml version="1.0"?>
<ownershipDocument>
  <periodOfReport>2026-12-15</periodOfReport>
  <issuer>
    <issuerCik>0000320193</issuerCik>
    <issuerName>Acme Corp</issuerName>
    <issuerTradingSymbol>ACME</issuerTradingSymbol>
  </issuer>
  <reportingOwner>
    <reportingOwnerId>
      <rptOwnerCik>0001111111</rptOwnerCik>
      <rptOwnerName>Jane Doe</rptOwnerName>
    </reportingOwnerId>
    <reportingOwnerRelationship>
      <isDirector>0</isDirector>
      <isOfficer>1</isOfficer>
      <isTenPercentOwner>0</isTenPercentOwner>
      <officerTitle>CFO</officerTitle>
    </reportingOwnerRelationship>
  </reportingOwner>
  <nonDerivativeTable>
    <nonDerivativeTransaction>
      <securityTitle><value>Common Stock</value></securityTitle>
      <transactionDate><value>2026-12-15</value></transactionDate>
      <transactionCoding><transactionCode>P</transactionCode></transactionCoding>
      <transactionAmounts>
        <transactionShares><value>1000</value></transactionShares>
        <transactionPricePerShare><value>150.25</value></transactionPricePerShare>
        <transactionAcquiredDisposedCode><value>A</value></transactionAcquiredDisposedCode>
      </transactionAmounts>
      <postTransactionAmounts>
        <sharesOwnedFollowingTransaction><value>12000</value></sharesOwnedFollowingTransaction>
      </postTransactionAmounts>
      <ownershipNature><directOrIndirectOwnership><value>D</value></directOrIndirectOwnership></ownershipNature>
    </nonDerivativeTransaction>
  </nonDerivativeTable>
  <derivativeTable>
    <derivativeTransaction>
      <securityTitle><value>Stock Option</value></securityTitle>
      <transactionDate><value>2026-12-15</value></transactionDate>
      <transactionCoding><transactionCode>M</transactionCode></transactionCoding>
      <transactionAmounts>
        <transactionShares><value>500</value></transactionShares>
        <transactionPricePerShare><value>80.00</value></transactionPricePerShare>
        <transactionAcquiredDisposedCode><value>D</value></transactionAcquiredDisposedCode>
      </transactionAmounts>
    </derivativeTransaction>
  </derivativeTable>
</ownershipDocument>"#;
        let report = parse_form4_xml(xml, "0000320193-26-000101").expect("form4");
        assert_eq!(report.issuer_cik.as_deref(), Some("0000320193"));
        assert_eq!(report.owners.len(), 1);
        assert!(report.owners[0].is_officer);
        assert_eq!(report.transactions.len(), 2);
        assert!(!report.transactions[0].is_derivative);
        assert_eq!(
            report.transactions[0].transaction_code.as_deref(),
            Some("P")
        );
        assert_eq!(report.transactions[0].shares, Some(1000.0));
        assert!(report.transactions[1].is_derivative);
        assert_eq!(
            report.transactions[1].transaction_code.as_deref(),
            Some("M")
        );
    }

    #[test]
    fn form13f_parses_namespaced_info_table_with_amendment_metadata() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<ns1:informationTable xmlns:ns1="http://www.sec.gov/edgar/document/thirteenf/informationtable">
  <ns1:infoTable>
    <ns1:nameOfIssuer>ACME CORP</ns1:nameOfIssuer>
    <ns1:titleOfClass>COM</ns1:titleOfClass>
    <ns1:cusip>037833100</ns1:cusip>
    <ns1:value>45000000</ns1:value>
    <ns1:shrsOrPrnAmt>
      <ns1:sshPrnamt>250000</ns1:sshPrnamt>
      <ns1:sshPrnamtType>SH</ns1:sshPrnamtType>
    </ns1:shrsOrPrnAmt>
    <ns1:investmentDiscretion>SOLE</ns1:investmentDiscretion>
    <ns1:votingAuthority>
      <ns1:Sole>250000</ns1:Sole>
      <ns1:Shared>0</ns1:Shared>
      <ns1:None>0</ns1:None>
    </ns1:votingAuthority>
  </ns1:infoTable>
</ns1:informationTable>"#;
        let report = parse_13f_info_table_xml(
            xml,
            "0001000001-26-000055",
            "2026-11-14",
            true,
            Some("RESTATEMENT"),
        )
        .expect("13f");
        assert!(report.is_amendment);
        assert_eq!(report.amendment_type.as_deref(), Some("RESTATEMENT"));
        assert_eq!(report.holdings.len(), 1);
        assert_eq!(report.holdings[0].cusip, "037833100");
        assert_eq!(report.holdings[0].value, 45_000_000);
        assert_eq!(report.holdings[0].voting_sole, 250_000);
    }

    #[test]
    fn extracts_distinct_8k_10k_and_10q_sections_skipping_toc() {
        let html_10k = r#"<!DOCTYPE html><html><body>
<script>alert("strip me")</script>
<p>Item 1A. Risk Factors 4</p>
<p>Item 1B. Unresolved Staff Comments 12</p>
<p>Item 7. Management's Discussion and Analysis 24</p>
<p>Item 8. Financial Statements 40</p>
<p>Item 1A. Risk Factors</p>
<p>Our business faces macroeconomic volatility, supply chain concentration, and regulatory shifts across key jurisdictions that could materially reduce operating margins and cash generation over multiple fiscal periods.</p>
<p>Item 1B. Unresolved Staff Comments</p>
<p>None.</p>
<p>Item 7. Management's Discussion and Analysis of Financial Condition</p>
<p>Consolidated revenue increased 14 percent year over year driven by recurring enterprise subscriptions, disciplined operating expense management, and improved gross margin expansion across all reporting segments.</p>
<p>Item 7A. Quantitative and Qualitative Disclosures</p>
</body></html>"#;

        let rf = extract_10k_10q_section(
            html_10k,
            "0000320193-26-000012",
            "2026-02-12",
            SecNarrativeSection::Form10KItem1ARiskFactors,
            4096,
        )
        .expect("10-K 1A");
        assert_eq!(rf.form, "10-K");
        assert!(rf.excerpt.contains("macroeconomic volatility"));
        assert!(!rf.excerpt.contains("strip me"));

        let mdna = extract_10k_10q_section(
            html_10k,
            "0000320193-26-000012",
            "2026-02-12",
            SecNarrativeSection::Form10KItem7Mdna,
            100,
        )
        .expect("10-K 7");
        assert!(mdna.truncated);
        assert_eq!(mdna.char_len, 100);

        let html_10q = r#"<html><body>
<p>Item 2. Management's Discussion and Analysis</p>
<p>Quarterly revenue grew 9 percent sequentially as software renewals accelerated and hardware inventory normalized across regional distribution partners worldwide.</p>
<p>Item 3. Quantitative and Qualitative Disclosures</p>
<p>Item 1A. Risk Factors</p>
<p>No material changes to the risk factors disclosed in Part I, Item 1A of the prior annual Form 10-K report during this interim quarterly reporting period.</p>
<p>Item 2. Unregistered Sales</p>
</body></html>"#;
        let q_mdna = extract_10k_10q_section(
            html_10q,
            "0000320193-26-000044",
            "2026-05-02",
            SecNarrativeSection::Form10QItem2Mdna,
            4096,
        )
        .expect("10-Q Item 2");
        assert_eq!(q_mdna.form, "10-Q");
        assert!(q_mdna.section_label.contains("Part I, Item 2"));
        assert!(q_mdna.excerpt.contains("Quarterly revenue grew 9 percent"));

        let html_8k = r#"<html><body>
<p>Item 2.02 Results of Operations and Financial Condition.</p>
<p>On October 30, 2026, Acme Corp issued a press release announcing financial results for its fourth fiscal quarter ended September 30, 2026, furnished herewith as Exhibit 99.1.</p>
<p>Item 9.01 Financial Statements and Exhibits.</p>
</body></html>"#;
        let k8 = extract_8k_item_202(html_8k, "0000320193-26-000088", "2026-10-30", 4096)
            .expect("8-K 2.02");
        assert_eq!(k8.form, "8-K");
        assert!(k8.excerpt.contains("Exhibit 99.1"));
        let ex = extract_exhibit_99_1(html_8k, "0000320193-26-000088", "2026-10-30", 4096)
            .expect("Ex 99.1");
        assert_eq!(ex.section, SecNarrativeSection::Form8KExhibit991);
    }

    #[test]
    fn repeated_start_markers_and_ampersands_stay_bounded_linear() {
        let repeated = "<p>Item 1A.</p>".repeat(5_000);
        let excerpt = extract_10k_10q_section(
            &repeated,
            "0000320193-26-000012",
            "2026-02-12",
            SecNarrativeSection::Form10KItem1ARiskFactors,
            256,
        )
        .expect("bounded extract");
        assert_eq!(excerpt.char_len, 256);
        assert!(excerpt.truncated);

        let amps = format!("<p>{}</p>", "&".repeat(100_000));
        let stripped = strip_html_safe(&amps, MAX_SEC_HTML_BYTES).expect("strip amps");
        assert_eq!(stripped.len(), 100_000);
        assert!(stripped.bytes().all(|b| b == b'&'));
    }

    #[test]
    fn form10q_with_toc_extracts_body_part_i_and_part_ii() {
        let html_10q_toc = r#"<html><body>
<p>PART I — FINANCIAL INFORMATION</p>
<p>Item 2. Management's Discussion and Analysis 2</p>
<p>Item 3. Quantitative and Qualitative Disclosures 10</p>
<p>PART II — OTHER INFORMATION</p>
<p>Item 1A. Risk Factors 12</p>
<p>Item 2. Unregistered Sales 14</p>
<p>PART I — FINANCIAL INFORMATION</p>
<p>Item 2. Management's Discussion and Analysis</p>
<p>Quarterly revenue grew 9 percent sequentially as software renewals accelerated and hardware inventory normalized across regional distribution partners worldwide.</p>
<p>Item 3. Quantitative and Qualitative Disclosures</p>
<p>PART II — OTHER INFORMATION</p>
<p>Item 1A. Risk Factors</p>
<p>No material changes to the risk factors disclosed in Part I, Item 1A of the prior annual Form 10-K report during this interim quarterly reporting period.</p>
<p>Item 2. Unregistered Sales</p>
</body></html>"#;

        let mdna = extract_10k_10q_section(
            html_10q_toc,
            "0000320193-26-000044",
            "2026-05-02",
            SecNarrativeSection::Form10QItem2Mdna,
            4096,
        )
        .expect("10-Q body Item 2");
        assert!(mdna.excerpt.contains("Quarterly revenue grew 9 percent"));
        assert!(!mdna.excerpt.contains("Unregistered Sales"));

        let rf = extract_10k_10q_section(
            html_10q_toc,
            "0000320193-26-000044",
            "2026-05-02",
            SecNarrativeSection::Form10QItem1ARiskFactors,
            4096,
        )
        .expect("10-Q body Part II Item 1A");
        assert!(
            rf.excerpt
                .contains("No material changes to the risk factors")
        );
        assert!(!rf.excerpt.contains("Quarterly revenue grew 9 percent"));
    }

    #[test]
    fn html_suppression_respects_tag_name_boundaries() {
        let html = r#"<html><body>
<stylesheet>meta</stylesheet>
<p>Keep me</p>
<script type="text/javascript">var s = "</scriptx>"; secret_payload();</script>
<p>Also keep</p>
</body></html>"#;
        let text = strip_html_safe(html, MAX_SEC_HTML_BYTES).expect("strip html");
        assert!(text.contains("Keep me"));
        assert!(text.contains("Also keep"));
        assert!(!text.contains("secret_payload"));
    }

    #[test]
    fn form13f_rejects_malformed_voting_authority_and_defaults_omitted() {
        let bad_xml = r#"<informationTable>
  <infoTable>
    <nameOfIssuer>ACME</nameOfIssuer>
    <titleOfClass>COM</titleOfClass>
    <cusip>037833100</cusip>
    <value>1000</value>
    <shrsOrPrnAmt><sshPrnamt>10</sshPrnamt><sshPrnamtType>SH</sshPrnamtType></shrsOrPrnAmt>
    <votingAuthority><Sole>1,000</Sole></votingAuthority>
  </infoTable>
</informationTable>"#;
        assert!(matches!(
            parse_13f_info_table_xml(bad_xml, "0001000001-26-000055", "2026-11-14", false, None),
            Err(SecFilingsError::MalformedXml { .. })
        ));

        let omitted_xml = r#"<informationTable>
  <infoTable>
    <nameOfIssuer>ACME</nameOfIssuer>
    <titleOfClass>COM</titleOfClass>
    <cusip>037833100</cusip>
    <value>1000</value>
    <shrsOrPrnAmt><sshPrnamt>10</sshPrnamt><sshPrnamtType>SH</sshPrnamtType></shrsOrPrnAmt>
    <votingAuthority><Sole>10</Sole></votingAuthority>
  </infoTable>
</informationTable>"#;
        let ok = parse_13f_info_table_xml(
            omitted_xml,
            "0001000001-26-000055",
            "2026-11-14",
            false,
            None,
        )
        .expect("omitted shared/none");
        assert_eq!(ok.holdings[0].voting_sole, 10);
        assert_eq!(ok.holdings[0].voting_shared, 0);
        assert_eq!(ok.holdings[0].voting_none, 0);
    }

    #[test]
    fn narrative_extractors_validate_filing_date() {
        let html = "<p>Item 2.02 Results of Operations.</p><p>Net income rose.</p>";
        assert!(matches!(
            extract_exhibit_99_1(html, "0000320193-26-000088", "2026/10/30", 4096),
            Err(SecFilingsError::InvalidIdentifier {
                field: "filing_date",
                ..
            })
        ));
        assert!(matches!(
            extract_10k_10q_section(
                html,
                "0000320193-26-000088",
                "not-a-date",
                SecNarrativeSection::Form8KItem202,
                4096,
            ),
            Err(SecFilingsError::InvalidIdentifier {
                field: "filing_date",
                ..
            })
        ));
    }
}
