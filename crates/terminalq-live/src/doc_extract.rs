//! Pure safe-Rust (`#![forbid(unsafe_code)]`) document text & chunk extraction
//! for the TerminalQ Local Document Vault (PRD-14 `T1402`).
//!
//! Supported formats:
//! - Text PDFs (`%PDF-`): 1-based page-numbered extraction with `FlateDecode`
//!   stream decompression (`flate2`, exact version pinned from `Cargo.lock`) and
//!   basic `BT`/`ET` `Tj`/`TJ` text operator parsing. Scanned/image-only PDFs
//!   with zero extractable text return [`DocumentExtractionStatus::ImageOnlyNoText`]
//!   honestly — zero OCR sidecars, zero Python/Node subprocesses.
//! - RFC 4180 CSV: header-aware 1-based row-numbered extraction with strict quote
//!   validation.
//! - Markdown & plain text: strict UTF-8, heading/section-offset aware bounded
//!   chunking.

#![forbid(unsafe_code)]

use std::io::Read;

use flate2::read::ZlibDecoder;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Default maximum characters per extracted chunk.
pub const DEFAULT_CHUNK_MAX_CHARS: usize = 1_200;
/// Maximum decompressed bytes allowed for a single PDF content stream (zip-bomb guard).
pub const MAX_DECOMPRESSED_STREAM_BYTES: usize = 16 * 1024 * 1024;
/// Maximum total decompressed bytes across an entire PDF document.
pub const MAX_TOTAL_DECOMPRESSED_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocumentKind {
    Pdf,
    Csv,
    Markdown,
    PlainText,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocumentExtractionStatus {
    Extracted,
    ImageOnlyNoText,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractedChunk {
    /// 0-based sequential chunk index within the document.
    pub chunk_seq: usize,
    /// 1-based page number (PDF), 1-based data row (CSV), or 1-based section index (Markdown/text).
    pub page_or_row: usize,
    /// Human-readable locator suffix (e.g., `"p.3"`, `"r.12"`, `"s.2"`).
    pub locator_label: String,
    /// Optional section heading (Markdown) or CSV column header summary.
    pub section_title: Option<String>,
    /// Inclusive UTF-8 char offset within the trimmed unit text (`page_or_row`).
    pub char_start: usize,
    /// Exclusive UTF-8 char offset within the trimmed unit text (`page_or_row`).
    pub char_end: usize,
    /// Bounded extracted text.
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentExtractionResult {
    pub kind: DocumentKind,
    pub status: DocumentExtractionStatus,
    pub unit_count: usize,
    pub chunks: Vec<ExtractedChunk>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum DocExtractError {
    #[error("document is empty")]
    EmptyDocument,
    #[error("invalid chunk budget: max_chars must be at least 64")]
    InvalidChunkBudget,
    #[error("invalid UTF-8 text encoding")]
    InvalidUtf8,
    #[error("text document contains NUL bytes")]
    ContainsNulByte,
    #[error("PDF missing %PDF- header magic bytes")]
    InvalidPdfHeader,
    #[error("encrypted or password-protected PDF is not supported")]
    EncryptedPdf,
    #[error("PDF stream exceeded safe decompression limit")]
    StreamDecompressionLimit,
    #[error("malformed RFC 4180 CSV at line {line}: {reason}")]
    MalformedCsv { line: usize, reason: &'static str },
}

/// Extracts bounded text chunks with exact 1-based provenance.
pub fn extract_document(
    kind: DocumentKind,
    bytes: &[u8],
    max_chunk_chars: usize,
) -> Result<DocumentExtractionResult, DocExtractError> {
    if bytes.is_empty() {
        return Err(DocExtractError::EmptyDocument);
    }
    if max_chunk_chars < 64 {
        return Err(DocExtractError::InvalidChunkBudget);
    }
    match kind {
        DocumentKind::Pdf => extract_pdf(bytes, max_chunk_chars),
        DocumentKind::Csv => extract_csv(bytes, max_chunk_chars),
        DocumentKind::Markdown => extract_markdown_or_text(bytes, true, max_chunk_chars),
        DocumentKind::PlainText => extract_markdown_or_text(bytes, false, max_chunk_chars),
    }
}

fn push_bounded_chunks(
    out: &mut Vec<ExtractedChunk>,
    page_or_row: usize,
    locator_label: &str,
    section_title: Option<String>,
    text: &str,
    max_chunk_chars: usize,
) {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return;
    }
    let chars: Vec<char> = trimmed.chars().collect();
    let total = chars.len();
    let mut start = 0usize;
    while start < total {
        let mut end = (start + max_chunk_chars).min(total);
        if end < total {
            // Prefer breaking on whitespace within the last 20% of the window.
            let floor = start + (max_chunk_chars * 4) / 5;
            if let Some(pos) = (floor..end).rev().find(|&i| chars[i].is_whitespace()) {
                end = pos;
            }
        }
        let slice_chars = &chars[start..end];
        let lead = slice_chars.iter().take_while(|c| c.is_whitespace()).count();
        let trail = slice_chars
            .iter()
            .rev()
            .take_while(|c| c.is_whitespace())
            .count();
        let piece_start = start + lead;
        let piece_end = end.saturating_sub(trail);
        if piece_start < piece_end {
            let piece: String = chars[piece_start..piece_end].iter().collect();
            let chunk_seq = out.len();
            out.push(ExtractedChunk {
                chunk_seq,
                page_or_row,
                locator_label: locator_label.to_owned(),
                section_title: section_title.clone(),
                char_start: piece_start,
                char_end: piece_end,
                text: piece,
            });
        }
        start = end;
        while start < total && chars[start].is_whitespace() {
            start += 1;
        }
    }
}

// ============================================================================
// Markdown & Plain Text
// ============================================================================

fn validate_clean_utf8(bytes: &[u8]) -> Result<&str, DocExtractError> {
    if bytes.contains(&0) {
        return Err(DocExtractError::ContainsNulByte);
    }
    std::str::from_utf8(bytes).map_err(|_| DocExtractError::InvalidUtf8)
}

fn extract_markdown_or_text(
    bytes: &[u8],
    parse_headings: bool,
    max_chunk_chars: usize,
) -> Result<DocumentExtractionResult, DocExtractError> {
    let text = validate_clean_utf8(bytes)?;
    let mut chunks = Vec::new();
    let mut section_idx = 1usize;
    let mut current_heading: Option<String> = None;
    let mut buffer = String::new();
    let mut saw_content = false;

    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r');
        if parse_headings {
            if let Some(heading) = parse_md_heading(line) {
                if !buffer.trim().is_empty() {
                    push_bounded_chunks(
                        &mut chunks,
                        section_idx,
                        &format!("s.{section_idx}"),
                        current_heading.clone(),
                        &buffer,
                        max_chunk_chars,
                    );
                    buffer.clear();
                    section_idx += 1;
                }
                current_heading = Some(heading.to_owned());
                buffer.push_str(line);
                buffer.push('\n');
                saw_content = true;
                continue;
            }
        }
        if !line.trim().is_empty() {
            saw_content = true;
        }
        buffer.push_str(line);
        buffer.push('\n');
    }

    if !buffer.trim().is_empty() {
        push_bounded_chunks(
            &mut chunks,
            section_idx,
            &format!("s.{section_idx}"),
            current_heading,
            &buffer,
            max_chunk_chars,
        );
    }

    let unit_count = if saw_content { section_idx } else { 0 };
    Ok(DocumentExtractionResult {
        kind: if parse_headings {
            DocumentKind::Markdown
        } else {
            DocumentKind::PlainText
        },
        status: DocumentExtractionStatus::Extracted,
        unit_count,
        chunks,
        warnings: Vec::new(),
    })
}

fn parse_md_heading(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = &trimmed[hashes..];
    if !rest.starts_with(' ') && !rest.starts_with('\t') {
        return None;
    }
    let title = rest.trim();
    if title.is_empty() { None } else { Some(title) }
}

// ============================================================================
// RFC 4180 CSV
// ============================================================================

/// Strictly parses RFC 4180 CSV bytes into header-aware rows.
pub fn parse_rfc4180_csv(input: &str) -> Result<Vec<Vec<String>>, DocExtractError> {
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut chars = input.chars().peekable();
    let mut in_quotes = false;
    let mut at_field_start = true;
    let mut line = 1usize;

    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    in_quotes = false;
                    // After a closing quote, only ',', '\r', '\n', or EOF may follow.
                    if let Some(&next) = chars.peek() {
                        if next != ',' && next != '\r' && next != '\n' {
                            return Err(DocExtractError::MalformedCsv {
                                line,
                                reason: "unexpected character after closing quote",
                            });
                        }
                    }
                }
            } else {
                if ch == '\n' {
                    line += 1;
                }
                field.push(ch);
            }
            continue;
        }

        match ch {
            '"' => {
                if !at_field_start {
                    return Err(DocExtractError::MalformedCsv {
                        line,
                        reason: "quote encountered inside unquoted field",
                    });
                }
                in_quotes = true;
                at_field_start = false;
            }
            ',' => {
                row.push(std::mem::take(&mut field));
                at_field_start = true;
            }
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
                at_field_start = true;
                line += 1;
            }
            '\n' => {
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
                at_field_start = true;
                line += 1;
            }
            _ => {
                field.push(ch);
                at_field_start = false;
            }
        }
    }

    if in_quotes {
        return Err(DocExtractError::MalformedCsv {
            line,
            reason: "unterminated quoted field",
        });
    }
    if !field.is_empty() || !row.is_empty() || !at_field_start {
        row.push(field);
        rows.push(row);
    }
    Ok(rows)
}

fn extract_csv(
    bytes: &[u8],
    max_chunk_chars: usize,
) -> Result<DocumentExtractionResult, DocExtractError> {
    let text = validate_clean_utf8(bytes)?;
    let rows = parse_rfc4180_csv(text)?;
    if rows.is_empty() {
        return Ok(DocumentExtractionResult {
            kind: DocumentKind::Csv,
            status: DocumentExtractionStatus::Extracted,
            unit_count: 0,
            chunks: Vec::new(),
            warnings: Vec::new(),
        });
    }
    let headers = &rows[0];
    let header_summary = headers.join(", ");
    let mut chunks = Vec::new();
    let mut data_row_count = 0usize;

    for (idx, row) in rows.iter().skip(1).enumerate() {
        if row.iter().all(|c| c.trim().is_empty()) {
            continue;
        }
        let row_num = idx + 1;
        data_row_count += 1;
        let formatted: Vec<String> = row
            .iter()
            .enumerate()
            .map(|(col, val)| {
                let h = headers.get(col).map(|s| s.trim()).filter(|s| !s.is_empty());
                match h {
                    Some(name) => format!("{name}: {}", val.trim()),
                    None => format!("col_{}: {}", col + 1, val.trim()),
                }
            })
            .collect();
        let line_text = formatted.join(" | ");
        push_bounded_chunks(
            &mut chunks,
            row_num,
            &format!("r.{row_num}"),
            Some(header_summary.clone()),
            &line_text,
            max_chunk_chars,
        );
    }

    Ok(DocumentExtractionResult {
        kind: DocumentKind::Csv,
        status: DocumentExtractionStatus::Extracted,
        unit_count: data_row_count,
        chunks,
        warnings: Vec::new(),
    })
}

// ============================================================================
// Pure safe-Rust text PDF extractor (zero OCR, zero subprocesses)
// ============================================================================

fn has_pdf_encrypt_entry(bytes: &[u8]) -> bool {
    let mut pos = 0usize;
    while pos < bytes.len() {
        let next_stream = find_subslice(&bytes[pos..], b"stream").map(|rel| pos + rel);
        let scan_end = next_stream.unwrap_or(bytes.len());
        let region = &bytes[pos..scan_end];
        let mut off = 0usize;
        while let Some(rel) = find_subslice(&region[off..], b"/Encrypt") {
            let after = off + rel + b"/Encrypt".len();
            let is_delim = after >= region.len()
                || matches!(
                    region[after],
                    b' ' | b'\t' | b'\r' | b'\n' | b'<' | b'>' | b'/' | b'[' | b']' | b'(' | b')'
                );
            if is_delim {
                return true;
            }
            off = after;
        }
        let Some(stream_start) = next_stream else {
            break;
        };
        let after_kw = stream_start + b"stream".len();
        let Some(end_rel) = find_subslice(&bytes[after_kw..], b"endstream") else {
            break;
        };
        pos = after_kw + end_rel + b"endstream".len();
    }
    false
}

fn extract_pdf(
    bytes: &[u8],
    max_chunk_chars: usize,
) -> Result<DocumentExtractionResult, DocExtractError> {
    if !bytes.starts_with(b"%PDF-") {
        return Err(DocExtractError::InvalidPdfHeader);
    }
    if has_pdf_encrypt_entry(bytes) {
        return Err(DocExtractError::EncryptedPdf);
    }

    // Parse streams in document order, retaining empty page slots across
    // textless streams so later pages keep their true 1-based page numbers.
    let mut total_decompressed = 0usize;
    let mut pages_text: Vec<Option<String>> = Vec::new();
    let mut search_from = 0usize;

    while let Some(stream_rel) = find_subslice(&bytes[search_from..], b"stream") {
        let stream_kw = search_from + stream_rel;
        let lookback = stream_kw.saturating_sub(512).max(search_from);
        let raw_dict = &bytes[lookback..stream_kw];
        let dict_slice = match find_last_subslice(raw_dict, b"<<") {
            Some(open) => &raw_dict[open..],
            None => raw_dict,
        };
        let is_flate = dict_slice.windows(12).any(|w| w == b"/FlateDecode");

        let mut data_start = stream_kw + b"stream".len();
        if data_start < bytes.len() && bytes[data_start] == b'\r' {
            data_start += 1;
        }
        if data_start < bytes.len() && bytes[data_start] == b'\n' {
            data_start += 1;
        }
        let Some(end_rel) = find_subslice(&bytes[data_start..], b"endstream") else {
            break;
        };
        let mut data_end = data_start + end_rel;
        if data_end > data_start && bytes[data_end - 1] == b'\n' {
            data_end -= 1;
        }
        if data_end > data_start && bytes[data_end - 1] == b'\r' {
            data_end -= 1;
        }
        search_from = data_start + end_rel + b"endstream".len();

        let raw_stream = &bytes[data_start..data_end];
        let decoded_owned: Vec<u8>;
        let stream_bytes: &[u8] = if is_flate {
            let remaining = MAX_TOTAL_DECOMPRESSED_BYTES.saturating_sub(total_decompressed);
            let limit = MAX_DECOMPRESSED_STREAM_BYTES.min(remaining);
            if limit == 0 {
                return Err(DocExtractError::StreamDecompressionLimit);
            }
            match decompress_zlib_bounded(raw_stream, limit) {
                Ok(decompressed) => {
                    total_decompressed += decompressed.len();
                    decoded_owned = decompressed;
                    &decoded_owned
                }
                Err(StreamDecodeError::SizeLimit) => {
                    return Err(DocExtractError::StreamDecompressionLimit);
                }
                Err(StreamDecodeError::Corrupt) => {
                    pages_text.push(None);
                    continue;
                }
            }
        } else {
            raw_stream
        };

        let extracted = parse_pdf_text_operators(stream_bytes);
        if extracted.trim().is_empty() {
            pages_text.push(None);
        } else {
            pages_text.push(Some(extracted));
        }
    }

    let has_any_text = pages_text.iter().any(Option::is_some);
    if !has_any_text {
        return Ok(DocumentExtractionResult {
            kind: DocumentKind::Pdf,
            status: DocumentExtractionStatus::ImageOnlyNoText,
            unit_count: 0,
            chunks: Vec::new(),
            warnings: vec![
                "No extractable text layer found in PDF (image_only_no_text; OCR is disabled)."
                    .to_owned(),
            ],
        });
    }

    let mut chunks = Vec::new();
    for (idx, maybe_text) in pages_text.iter().enumerate() {
        let Some(page_text) = maybe_text.as_deref() else {
            continue;
        };
        let page_num = idx + 1;
        push_bounded_chunks(
            &mut chunks,
            page_num,
            &format!("p.{page_num}"),
            None,
            page_text,
            max_chunk_chars,
        );
    }

    Ok(DocumentExtractionResult {
        kind: DocumentKind::Pdf,
        status: DocumentExtractionStatus::Extracted,
        unit_count: pages_text.len(),
        chunks,
        warnings: Vec::new(),
    })
}

enum StreamDecodeError {
    SizeLimit,
    Corrupt,
}

fn decompress_zlib_bounded(input: &[u8], max_bytes: usize) -> Result<Vec<u8>, StreamDecodeError> {
    let mut decoder = ZlibDecoder::new(input);
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = decoder
            .read(&mut buf)
            .map_err(|_| StreamDecodeError::Corrupt)?;
        if n == 0 {
            break;
        }
        if out.len() + n > max_bytes {
            return Err(StreamDecodeError::SizeLimit);
        }
        out.extend_from_slice(&buf[..n]);
    }
    Ok(out)
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn find_last_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).rposition(|w| w == needle)
}

fn parse_pdf_text_operators(stream: &[u8]) -> String {
    let mut out = String::new();
    let mut i = 0usize;
    let mut in_text = false;
    let mut in_array = false;
    let mut last_literal: Option<String> = None;
    let mut array_parts: Vec<String> = Vec::new();

    while i < stream.len() {
        let b = stream[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'%' {
            while i < stream.len() && stream[i] != b'\n' && stream[i] != b'\r' {
                i += 1;
            }
            continue;
        }
        if b == b'(' {
            let (lit, next_i) = read_pdf_literal_string(stream, i);
            if in_array {
                array_parts.push(lit);
            } else {
                last_literal = Some(lit);
            }
            i = next_i;
            continue;
        }
        if b == b'[' {
            in_array = true;
            array_parts.clear();
            i += 1;
            continue;
        }
        if b == b']' {
            in_array = false;
            i += 1;
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'\'' || b == b'"' {
            let start = i;
            while i < stream.len()
                && (stream[i].is_ascii_alphanumeric()
                    || stream[i] == b'*'
                    || stream[i] == b'\''
                    || stream[i] == b'"')
            {
                i += 1;
            }
            let op = &stream[start..i];
            match op {
                b"BT" => in_text = true,
                b"ET" => {
                    in_text = false;
                    if !out.is_empty() && !out.ends_with('\n') {
                        out.push('\n');
                    }
                }
                b"Tj" | b"'" | b"\"" if in_text => {
                    if let Some(lit) = last_literal.take() {
                        append_pdf_piece(&mut out, &lit);
                        if op == b"'" || op == b"\"" {
                            out.push('\n');
                        }
                    }
                }
                b"TJ" if in_text => {
                    let joined = array_parts.concat();
                    array_parts.clear();
                    append_pdf_piece(&mut out, &joined);
                }
                b"T*" | b"Td" | b"TD"
                    if in_text
                        && !out.is_empty()
                        && !out.ends_with('\n')
                        && !out.ends_with(' ') =>
                {
                    out.push(' ');
                }
                _ => {}
            }
            continue;
        }
        i += 1;
    }
    out.trim().to_owned()
}

fn append_pdf_piece(out: &mut String, piece: &str) {
    let trimmed = piece.trim();
    if trimmed.is_empty() {
        return;
    }
    if !out.is_empty() && !out.ends_with('\n') && !out.ends_with(' ') {
        out.push(' ');
    }
    out.push_str(trimmed);
}

fn read_pdf_literal_string(stream: &[u8], start: usize) -> (String, usize) {
    let mut i = start + 1;
    let mut depth = 1usize;
    let mut buf = Vec::new();
    while i < stream.len() && depth > 0 {
        let b = stream[i];
        if b == b'\\' && i + 1 < stream.len() {
            i += 1;
            match stream[i] {
                b'n' => buf.push(b'\n'),
                b'r' => buf.push(b'\r'),
                b't' => buf.push(b'\t'),
                b'b' => buf.push(0x08),
                b'f' => buf.push(0x0c),
                b'(' => buf.push(b'('),
                b')' => buf.push(b')'),
                b'\\' => buf.push(b'\\'),
                b'\r' | b'\n' => {}
                other => buf.push(other),
            }
            i += 1;
            continue;
        }
        if b == b'(' {
            depth += 1;
            buf.push(b);
        } else if b == b')' {
            depth -= 1;
            if depth > 0 {
                buf.push(b);
            }
        } else {
            buf.push(b);
        }
        i += 1;
    }
    let decoded = String::from_utf8_lossy(&buf).into_owned();
    (decoded, i)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::ZlibEncoder;
    use std::io::Write;

    fn make_pdf_with_streams(streams: &[(&[u8], bool)]) -> Vec<u8> {
        let mut out = Vec::from(&b"%PDF-1.4\n"[..]);
        for (idx, (content, compress)) in streams.iter().enumerate() {
            let payload = if *compress {
                let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
                enc.write_all(content).unwrap();
                enc.finish().unwrap()
            } else {
                content.to_vec()
            };
            let header = if *compress {
                format!(
                    "{} 0 obj\n<< /Length {} /Filter /FlateDecode >>\nstream\n",
                    idx + 1,
                    payload.len()
                )
            } else {
                format!(
                    "{} 0 obj\n<< /Length {} >>\nstream\n",
                    idx + 1,
                    payload.len()
                )
            };
            out.extend_from_slice(header.as_bytes());
            out.extend_from_slice(&payload);
            out.extend_from_slice(b"\nendstream\nendobj\n");
        }
        out.extend_from_slice(b"%%EOF\n");
        out
    }

    #[test]
    fn extracts_multipage_flate_and_plain_pdf_with_1_based_pages() {
        let pdf = make_pdf_with_streams(&[
            (
                b"BT /F1 12 Tf (Gross margin expanded 180 bps in Q3.) Tj ET",
                false,
            ),
            (
                b"BT /F1 12 Tf [(Guidance ) -20 (raised ) -10 (to 75%.)] TJ ET",
                true,
            ),
        ]);
        let res = extract_document(DocumentKind::Pdf, &pdf, DEFAULT_CHUNK_MAX_CHARS).unwrap();
        assert_eq!(res.status, DocumentExtractionStatus::Extracted);
        assert_eq!(res.unit_count, 2);
        assert_eq!(res.chunks.len(), 2);
        assert_eq!(res.chunks[0].page_or_row, 1);
        assert_eq!(res.chunks[0].locator_label, "p.1");
        assert!(res.chunks[0].text.contains("Gross margin expanded 180 bps"));
        assert_eq!(res.chunks[1].page_or_row, 2);
        assert_eq!(res.chunks[1].locator_label, "p.2");
        assert!(res.chunks[1].text.contains("Guidance raised to 75%."));
    }

    #[test]
    fn reports_image_only_no_text_for_scanned_pdf() {
        let pdf = make_pdf_with_streams(&[(b"q 100 0 0 100 0 0 cm /Im0 Do Q", false)]);
        let res = extract_document(DocumentKind::Pdf, &pdf, DEFAULT_CHUNK_MAX_CHARS).unwrap();
        assert_eq!(res.status, DocumentExtractionStatus::ImageOnlyNoText);
        assert_eq!(res.unit_count, 0);
        assert!(res.chunks.is_empty());
        assert!(res.warnings[0].contains("image_only_no_text"));
    }

    #[test]
    fn rejects_spoofed_and_encrypted_pdfs() {
        assert_eq!(
            extract_document(DocumentKind::Pdf, b"MZ\x90\x00not a pdf", 128),
            Err(DocExtractError::InvalidPdfHeader)
        );
        assert_eq!(
            extract_document(DocumentKind::Pdf, b"%PDF-1.7\n<< /Encrypt 5 0 R >>", 128),
            Err(DocExtractError::EncryptedPdf)
        );
    }

    #[test]
    fn extracts_rfc4180_csv_with_headers_and_1_based_rows() {
        let csv = b"Supplier,Region,LeadTimeDays\r\n\"Alpha, Inc.\",US,14\r\nBeta Corp,\"EU \"\"West\"\"\",21\r\n";
        let res = extract_document(DocumentKind::Csv, csv, DEFAULT_CHUNK_MAX_CHARS).unwrap();
        assert_eq!(res.status, DocumentExtractionStatus::Extracted);
        assert_eq!(res.unit_count, 2);
        assert_eq!(res.chunks[0].page_or_row, 1);
        assert_eq!(res.chunks[0].locator_label, "r.1");
        assert!(res.chunks[0].text.contains("Supplier: Alpha, Inc."));
        assert_eq!(res.chunks[1].page_or_row, 2);
        assert!(res.chunks[1].text.contains("Region: EU \"West\""));
    }

    #[test]
    fn rejects_malformed_csv_and_binary_text_inputs() {
        assert!(matches!(
            extract_document(DocumentKind::Csv, b"a,b\n\"unterminated,2", 128),
            Err(DocExtractError::MalformedCsv { .. })
        ));
        assert_eq!(
            extract_document(DocumentKind::Markdown, b"hello\0world", 128),
            Err(DocExtractError::ContainsNulByte)
        );
        assert_eq!(
            extract_document(DocumentKind::PlainText, &[0xff, 0xfe, 0xfd], 128),
            Err(DocExtractError::InvalidUtf8)
        );
    }

    #[test]
    fn preserves_page_numbers_across_blank_pages_and_clamps_flate_lookback() {
        let pdf = make_pdf_with_streams(&[
            (b"q 100 0 0 100 0 0 cm /Im0 Do Q", true),
            (
                b"BT /F1 12 Tf (Page two mentions /Encrypt safely.) Tj ET",
                false,
            ),
        ]);
        let res = extract_document(DocumentKind::Pdf, &pdf, DEFAULT_CHUNK_MAX_CHARS).unwrap();
        assert_eq!(res.status, DocumentExtractionStatus::Extracted);
        assert_eq!(res.unit_count, 2);
        assert_eq!(res.chunks.len(), 1);
        assert_eq!(res.chunks[0].page_or_row, 2);
        assert_eq!(res.chunks[0].locator_label, "p.2");
        assert!(
            res.chunks[0]
                .text
                .contains("Page two mentions /Encrypt safely.")
        );
    }

    #[test]
    fn enforces_flate_decompression_size_limit_and_trailing_empty_csv_quote() {
        let big = vec![b'A'; MAX_DECOMPRESSED_STREAM_BYTES + 1024];
        let pdf = make_pdf_with_streams(&[(&big, true)]);
        assert_eq!(
            extract_document(DocumentKind::Pdf, &pdf, DEFAULT_CHUNK_MAX_CHARS),
            Err(DocExtractError::StreamDecompressionLimit)
        );
        let parsed = parse_rfc4180_csv("\"\"").unwrap();
        assert_eq!(parsed, vec![vec!["".to_owned()]]);
    }

    #[test]
    fn extracts_markdown_sections_with_bounded_chunks() {
        let md = "# Overview\nFirst section body text.\n\n## Margin Outlook\nManagement guided higher gross margins for the next two quarters.\n";
        let res = extract_document(DocumentKind::Markdown, md.as_bytes(), 80).unwrap();
        assert_eq!(res.status, DocumentExtractionStatus::Extracted);
        assert_eq!(res.chunks[0].section_title.as_deref(), Some("Overview"));
        assert!(
            res.chunks
                .iter()
                .any(|c| c.section_title.as_deref() == Some("Margin Outlook"))
        );
        assert!(res.chunks.iter().all(|c| c.text.chars().count() <= 80));
    }
}
