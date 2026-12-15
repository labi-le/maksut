//! Shared phase texts and sanitizing for the thought-cloud progress writer.

use crate::chat_text::{is_bidi_or_control, strip_url_schemes, truncate_text};
use crate::search::clean_text;
use url::Url;

/// Hard cap for one progress phase after sanitizing.
pub(crate) const PHASE_MAX_CHARS: usize = 240;

/// Character cap for a query echoed in one progress phase.
const PROGRESS_QUERY_CHARS: usize = 60;

/// Sanitizes an untrusted fragment into bounded one-line plain text.
pub(crate) fn sanitize_fragment(raw: &str, max_chars: usize) -> String {
    let raw_limit = max_chars.saturating_mul(8).max(512);
    let bounded = truncate_text(raw, raw_limit);
    let cleaned = clean_text(&bounded);
    let mut text = String::with_capacity(cleaned.len());
    for ch in cleaned.chars() {
        if is_bidi_or_control(ch) {
            continue;
        }
        match ch {
            '[' => text.push('('),
            ']' => text.push(')'),
            '@' => text.push(' '),
            _ => text.push(ch),
        }
    }
    let stripped = strip_url_schemes(&text);
    truncate_text(
        &stripped.split_whitespace().collect::<Vec<_>>().join(" "),
        max_chars,
    )
}

/// Sanitized, bounded query fragment matching the research progress line.
pub(crate) fn bounded_query(query: &str) -> String {
    let mut text = sanitize_fragment(query, PROGRESS_QUERY_CHARS);
    let full = sanitize_fragment(query, query.chars().count().max(PROGRESS_QUERY_CHARS));
    if full.chars().count() > PROGRESS_QUERY_CHARS {
        text.push('…');
    }
    text
}

/// `: «query»` suffix for a phase verb, empty when the sanitized query is empty.
pub(crate) fn query_suffix(query: &str) -> String {
    let bounded = bounded_query(query);
    if bounded.is_empty() {
        String::new()
    } else {
        format!(": «{bounded}»")
    }
}

/// Sanitized host-only label for a URL: no credentials, port, path or query.
pub(crate) fn host_label(url: &Url) -> String {
    let host = url
        .host_str()
        .unwrap_or_default()
        .trim_end_matches('.')
        .trim();
    let sanitized = phase_text(host);
    if sanitized.is_empty() {
        "сайт".to_owned()
    } else {
        sanitized
    }
}

/// Phase shown after a tool round completes, before the next model request.
pub(crate) fn processing_text() -> String {
    "Обрабатываю результаты".to_owned()
}

/// Terminal phase shown right before the final answer replaces the bubble.
pub(crate) fn answer_text() -> String {
    "Формирую ответ".to_owned()
}

/// Makes a phase one bounded line of plain text: strips markup, decodes
/// entities, drops control and bidi characters, neutralizes mentions and URL
/// schemes, and caps the result at `PHASE_MAX_CHARS`.
pub(crate) fn phase_text(raw: &str) -> String {
    let raw_limit = PHASE_MAX_CHARS.saturating_mul(8).max(512);
    let bounded = truncate_text(raw, raw_limit);
    let cleaned = clean_text(&bounded);
    let mut text = String::with_capacity(cleaned.len());
    for ch in cleaned.chars() {
        if is_bidi_or_control(ch) {
            continue;
        }
        match ch {
            '[' => text.push('('),
            ']' => text.push(')'),
            '@' => text.push(' '),
            _ => text.push(ch),
        }
    }
    let stripped = strip_url_schemes(&text);
    let line = stripped.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() > PHASE_MAX_CHARS {
        let mut cut = truncate_text(&line, PHASE_MAX_CHARS.saturating_sub(1));
        cut.push('…');
        cut
    } else {
        line
    }
}
