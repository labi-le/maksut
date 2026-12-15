//! Shared phase texts and sanitizing for the thought-cloud progress writer.

use crate::chat_text::{is_bidi_or_control, strip_url_schemes, truncate_text};
use crate::search::clean_text;

/// Hard cap for one progress phase after sanitizing.
pub(crate) const PHASE_MAX_CHARS: usize = 240;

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
