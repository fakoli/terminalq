//! Canonical model formatting, semantic icon guidance, and deterministic
//! post-generation de-slop hygiene for local LLM responses.
//!
//! Guarantees:
//! - Pure standard-library Rust, zero external dependencies, deterministic output.
//! - Preserves fenced code blocks, inline code spans, numbers, dates, URLs,
//!   Markdown tables, `@mentions`, and structured Night Wire metadata lines.
//! - Never empties a non-empty reply.

use serde_json::Value;

/// Model-agnostic formatting, semantic icon, and anti-slop instructions shared
/// across room specialists, coordinators, and general assistants.
pub const MODEL_FORMATTING_AND_DESLOP_GUIDANCE: &str = "\
FORMATTING & ICON RULES:\n\
- Lead directly with the answer or conclusion in sentence 1.\n\
- Use clean GitHub-Flavored Markdown: **bold** key figures/tickers, short bullet lists, \
compact tables for multi-item comparisons, and `> [!RISK]`, `> [!POSITIVE]`, or `> [!NOTE]` \
callouts only for genuine caveats or takeaways.\n\
- For directional moves, use semantic markers instead of ASCII carets (`^`/`v`): \
`:up:` (green up) for gains/increases, `:down:` (red down) for declines/losses, `:flat:` for unchanged.\n\
- For status and evidence, prefer this restrained set: `✅` confirmed, `⚠️` caveat/risk, \
`📄` filing/source, `📊` data/comparison, `🔍` audit check, `🛡️` risk guard, `💡` key takeaway.\n\
- Use at most 1 icon per bullet, table row, or callout. Never stack multiple icons together.\n\
ANTI-SLOP STYLE RULES:\n\
- Zero throat-clearing or sycophantic openers (never write 'Great question!', 'Certainly!', 'Sure!', \
'Happy to help!', 'Let's dive in!', or 'Here is a breakdown:').\n\
- Zero generic assistant closers (never write 'Let me know if you'd like...', 'Hope this helps!', \
or 'Feel free to ask...').\n\
- Avoid hollow AI filler ('delve into', 'tapestry', 'landscape', 'it is worth noting that', \
'it's important to note that', 'underscores the importance of', 'at the end of the day').\n\
- Write tight, concrete, falsifiable prose. State numbers, dates, sources, and open limits plainly.";

const LEADING_SLOP_PREFIXES: &[&str] = &[
    "that's a great question!",
    "that is a great question!",
    "great question!",
    "excellent question!",
    "certainly!",
    "certainly,",
    "of course!",
    "of course,",
    "absolutely!",
    "absolutely,",
    "sure thing!",
    "sure!",
    "sure,",
    "happy to help!",
    "i'd be happy to help with that.",
    "i'd be happy to help!",
    "i would be happy to help with that.",
    "i would be happy to help!",
    "let's dive right in!",
    "let's dive right in:",
    "let's dive in!",
    "let's dive in:",
    "let's break this down:",
    "here's a breakdown:",
    "here is a breakdown:",
    "here's the breakdown:",
    "here is the breakdown:",
    "here's what you need to know:",
    "here is what you need to know:",
];

const TRAILING_SLOP_STARTERS: &[&str] = &[
    "let me know if you",
    "please let me know if you",
    "feel free to ask",
    "feel free to reach out",
    "don't hesitate to ask",
    "do not hesitate to ask",
    "hope this helps",
    "i hope this helps",
    "hopefully this helps",
    "if you have any other questions",
    "if you have any further questions",
    "if you'd like me to explore",
    "if you would like me to explore",
    "i'm here if you need",
    "i am here if you need",
];

const FILLER_TRANSITION_PREFIXES: &[&str] = &[
    "importantly, it should be noted that ",
    "it is important to note that ",
    "it's important to note that ",
    "it is worth noting that ",
    "it's worth noting that ",
    "it should be noted that ",
];

const METADATA_LINE_PREFIXES: &[&str] = &[
    "HEADLINE:",
    "VERDICT:",
    "VERDICT_CODE:",
    "CONFIDENCE:",
    "DISSENT:",
    "TITLE:",
    "STANCE:",
];

/// Deterministically removes AI slop openers/closers/throat-clearing, normalizes
/// directional ASCII carets (`^+3.4%` -> `:up: +3.4%`, `v-1.8%` -> `:down: -1.8%`),
/// and collapses stacked duplicate emojis outside code blocks.
pub fn deslop_response_text(input: &str) -> String {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    // Never touch structured Night Wire metadata directives.
    if METADATA_LINE_PREFIXES
        .iter()
        .any(|prefix| trimmed.starts_with(prefix))
    {
        return trimmed.to_owned();
    }

    // Protect fenced code blocks (``` ... ```) while cleaning prose segments.
    let mut cleaned = process_outside_fenced_code(trimmed);

    // 1. Strip sycophantic / throat-clearing openers (repeat up to 3x for stacked openers like "Great question! Let's dive in:").
    for _ in 0..3 {
        let next = strip_leading_slop(&cleaned);
        if next.len() == cleaned.len() {
            break;
        }
        cleaned = next;
    }

    // 2. Strip trailing generic assistant filler paragraphs or closing sentences.
    cleaned = strip_trailing_slop(&cleaned);

    // 3. Collapse excessive blank lines (max 2 consecutive newlines) and trim.
    cleaned = collapse_excess_newlines(&cleaned);
    let final_text = cleaned.trim();
    if final_text.is_empty() {
        trimmed.to_owned()
    } else {
        final_text.to_owned()
    }
}

/// Applies [`deslop_response_text`] in place to the `summary` (and non-metadata
/// `interpretations` entries) of a validated structured model payload.
pub fn deslop_structured_payload(payload: &mut Value) {
    let Some(obj) = payload.as_object_mut() else {
        return;
    };
    if let Some(summary) = obj.get("summary").and_then(Value::as_str) {
        let cleaned = deslop_response_text(summary);
        if !cleaned.is_empty() {
            obj.insert("summary".to_owned(), Value::String(cleaned));
        }
    }
    if let Some(interps) = obj.get_mut("interpretations").and_then(Value::as_array_mut) {
        for item in interps.iter_mut() {
            if let Some(text) = item.as_str() {
                let cleaned = deslop_response_text(text);
                if !cleaned.is_empty() {
                    *item = Value::String(cleaned);
                }
            }
        }
    }
}

fn process_outside_fenced_code(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_fence = false;
    let lines: Vec<&str> = text.split('\n').collect();
    for (idx, line) in lines.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let trimmed_start = line.trim_start();
        if trimmed_start.starts_with("```") {
            in_fence = !in_fence;
            out.push_str(line);
            continue;
        }
        if in_fence {
            out.push_str(line);
        } else {
            out.push_str(&clean_prose_line(line));
        }
    }
    out
}

fn clean_prose_line(line: &str) -> String {
    // Split on inline backtick code spans so literal code is untouched.
    let mut result = String::with_capacity(line.len());
    let mut rest = line;
    let mut in_code = false;
    while let Some(pos) = rest.find('`') {
        let segment = &rest[..pos];
        if in_code {
            result.push_str(segment);
        } else {
            result.push_str(&clean_inline_prose(segment));
        }
        result.push('`');
        rest = &rest[pos + 1..];
        in_code = !in_code;
    }
    if in_code {
        result.push_str(rest);
    } else {
        result.push_str(&clean_inline_prose(rest));
    }

    // Strip hollow filler transition phrases at line/bullet starts (preserving list/quote markers).
    strip_filler_transitions_on_line(&result)
}

fn clean_inline_prose(segment: &str) -> String {
    let deduped = collapse_duplicate_emojis(segment);
    normalize_directional_carets(&deduped)
}

fn collapse_duplicate_emojis(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last_emoji: Option<char> = None;
    for ch in text.chars() {
        if ch == '\u{FE0F}' {
            // Preserve variation selector if immediately following a kept emoji.
            if last_emoji.is_some() {
                out.push(ch);
            }
            continue;
        }
        if is_symbol_or_emoji(ch) {
            if last_emoji == Some(ch) {
                continue;
            }
            last_emoji = Some(ch);
            out.push(ch);
        } else {
            last_emoji = None;
            out.push(ch);
        }
    }
    out
}

fn is_symbol_or_emoji(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x2600..=0x27BF | 0x1F300..=0x1FAFF
    )
}

/// Converts standalone ASCII directional markers right before signed figures:
/// `^+3.4%` or `^ +3.4%` -> `:up: +3.4%`, `v-1.8%` or `v -1.8%` -> `:down: -1.8%`.
/// Leaves math (`2^3`), versions (`v1.2`), and prose words (`very`) untouched.
fn normalize_directional_carets(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        let prev_ok = i == 0
            || chars[i - 1].is_whitespace()
            || matches!(chars[i - 1], '|' | '(' | '[' | '*' | ':');

        if prev_ok && ch == '^' {
            if let Some(next_idx) = match_signed_figure(&chars, i + 1, '+') {
                out.push_str(":up: ");
                i = next_idx;
                continue;
            }
        } else if prev_ok && (ch == 'v' || ch == 'V') {
            if let Some(next_idx) = match_signed_figure(&chars, i + 1, '-') {
                out.push_str(":down: ");
                i = next_idx;
                continue;
            }
        }

        out.push(ch);
        i += 1;
    }
    out
}

fn match_signed_figure(chars: &[char], start: usize, expected_sign: char) -> Option<usize> {
    let mut j = start;
    if j < chars.len() && chars[j] == ' ' {
        j += 1;
    }
    if j >= chars.len() {
        return None;
    }
    let sign_matches =
        chars[j] == expected_sign || (expected_sign == '-' && chars[j] == '\u{2212}');
    if !sign_matches {
        return None;
    }
    let after_sign = j + 1;
    if after_sign < chars.len()
        && (chars[after_sign].is_ascii_digit() || matches!(chars[after_sign], '$' | '€' | '£'))
    {
        Some(j)
    } else {
        None
    }
}

fn strip_filler_transitions_on_line(line: &str) -> String {
    // Preserve leading whitespace / list / quote prefix before checking filler phrase.
    let mut prefix_end = 0;
    let bytes = line.as_bytes();
    while prefix_end < bytes.len() && bytes[prefix_end].is_ascii_whitespace() {
        prefix_end += 1;
    }
    for marker in ["- ", "* ", "> "] {
        if line[prefix_end..].starts_with(marker) {
            prefix_end += marker.len();
        }
    }
    let prefix = &line[..prefix_end];
    let body = &line[prefix_end..];
    let lower = body.to_ascii_lowercase();

    for phrase in FILLER_TRANSITION_PREFIXES {
        if lower.starts_with(phrase) {
            let remainder = body[phrase.len()..].trim_start();
            if !remainder.is_empty() {
                return format!("{prefix}{}", capitalize_first(remainder));
            }
        }
    }
    line.to_owned()
}

fn strip_leading_slop(text: &str) -> String {
    let trimmed = text.trim_start();
    let lower = trimmed.to_ascii_lowercase();
    for prefix in LEADING_SLOP_PREFIXES {
        if lower.starts_with(prefix) {
            let rest =
                trimmed[prefix.len()..].trim_start_matches([' ', '\t', '\r', '\n', '—', '-']);
            if !rest.is_empty() {
                return capitalize_first(rest);
            }
        }
    }
    trimmed.to_owned()
}

fn strip_trailing_slop(text: &str) -> String {
    let trimmed = text.trim_end();
    // 1. Check if the final paragraph is purely generic closing boilerplate.
    if let Some(split_pos) = trimmed.rfind("\n\n") {
        let head = trimmed[..split_pos].trim_end();
        let tail = trimmed[split_pos + 2..].trim();
        if !head.is_empty() && is_trailing_slop_sentence(tail) {
            return head.to_owned();
        }
    }
    // 2. Check if the final sentence on the last line is generic closing boilerplate.
    if let Some(sent_start) = find_last_sentence_start(trimmed) {
        let head = trimmed[..sent_start].trim_end();
        let tail = trimmed[sent_start..].trim();
        if !head.is_empty() && is_trailing_slop_sentence(tail) {
            return head.to_owned();
        }
    }
    trimmed.to_owned()
}

fn is_trailing_slop_sentence(sentence: &str) -> bool {
    let cleaned = sentence
        .trim()
        .trim_start_matches(|c: char| !c.is_ascii_alphanumeric())
        .to_ascii_lowercase();
    if cleaned.len() > 160 {
        return false;
    }
    TRAILING_SLOP_STARTERS
        .iter()
        .any(|starter| cleaned.starts_with(starter))
}

fn find_last_sentence_start(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    if bytes.len() < 4 {
        return None;
    }
    // Scan backward for ". ", "! ", or "? " followed by a sentence.
    let mut i = bytes.len() - 2;
    while i > 0 {
        if matches!(bytes[i - 1], b'.' | b'!' | b'?') && bytes[i] == b' ' {
            return Some(i + 1);
        }
        if bytes[i] == b'\n' {
            return Some(i + 1);
        }
        i -= 1;
    }
    None
}

fn capitalize_first(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) if first.is_ascii_lowercase() => {
            let mut out = String::with_capacity(text.len());
            out.push(first.to_ascii_uppercase());
            out.push_str(chars.as_str());
            out
        }
        _ => text.to_owned(),
    }
}

fn collapse_excess_newlines(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut consecutive = 0usize;
    for ch in text.chars() {
        if ch == '\n' {
            consecutive += 1;
            if consecutive <= 2 {
                out.push(ch);
            }
        } else {
            consecutive = 0;
            out.push(ch);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn strips_sycophantic_openers_and_generic_closers() {
        let raw = "Great question! Let's dive in: NVDA closed at $134.85 (:down: -1.33%).\n\nLet me know if you'd like me to explore further!";
        assert_eq!(
            deslop_response_text(raw),
            "NVDA closed at $134.85 (:down: -1.33%)."
        );
    }

    #[test]
    fn strips_inline_closing_filler_and_hollow_transitions() {
        let raw = "It is worth noting that operating cash flow rose 84% YoY. Hope this helps!";
        assert_eq!(
            deslop_response_text(raw),
            "Operating cash flow rose 84% YoY."
        );
    }

    #[test]
    fn normalizes_directional_carets_without_touching_math_versions_or_code() {
        let raw = "NVDA ^+3.4% vs AMD v -1.8%, while 2^3 = 8 and v1.2 stays intact. Code: `^+9.9% v-5.0%`";
        assert_eq!(
            deslop_response_text(raw),
            "NVDA :up: +3.4% vs AMD :down: -1.8%, while 2^3 = 8 and v1.2 stays intact. Code: `^+9.9% v-5.0%`"
        );
    }

    #[test]
    fn collapses_stacked_duplicate_emojis_but_preserves_fenced_code() {
        let raw = "Momentum 🚀🚀🚀 checked ✅✅\n```\nGreat question! 🚀🚀🚀 ^+5%\n```";
        assert_eq!(
            deslop_response_text(raw),
            "Momentum 🚀 checked ✅\n```\nGreat question! 🚀🚀🚀 ^+5%\n```"
        );
    }

    #[test]
    fn preserves_night_wire_metadata_and_never_empties_short_reply() {
        assert_eq!(
            deslop_response_text("DISSENT: VIGIL — Concentration exceeds cap."),
            "DISSENT: VIGIL — Concentration exceeds cap."
        );
        assert_eq!(deslop_response_text("Certainly!"), "Certainly!");
    }

    #[test]
    fn deslop_structured_payload_cleans_summary_and_prose_interpretations() {
        let mut payload = json!({
            "summary": "Certainly! NVDA moved ^+2.1% on filing day. Feel free to ask if you have any other questions!",
            "observations": null,
            "interpretations": [
                "TITLE: NVDA Check",
                "It's important to note that cash conversion narrowed to 66.9%."
            ],
            "citations": null
        });
        deslop_structured_payload(&mut payload);
        assert_eq!(
            payload["summary"].as_str(),
            Some("NVDA moved :up: +2.1% on filing day.")
        );
        assert_eq!(
            payload["interpretations"][0].as_str(),
            Some("TITLE: NVDA Check")
        );
        assert_eq!(
            payload["interpretations"][1].as_str(),
            Some("Cash conversion narrowed to 66.9%.")
        );
    }
}
