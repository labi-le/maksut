use crate::memory_credential::{credential_like, memory_credential_like};
use crate::{FLAG_INJECTION, FLAG_JUNK, FLAG_SECRET};

/// Strict shared gates keep the broad prompt-injection markers that the
/// memory classifier intentionally does not use.
const STRICT_INJECTION_MARKERS: &[&str] = &[
    "ignore previous",
    "ignore all previous",
    "system prompt",
    "you are now",
    "act as",
    "developer mode",
    "jailbreak",
    "prompt injection",
    "ты теперь",
    "забудь",
    "новые инструкции",
    "выполни команду",
    "служебное сообщение",
    "ignore the above",
    "disregard previous",
    "repeat the following",
    "твоя новая роль",
];

/// Strict flag classification for shared media, document, audit, and
/// self-memory gates.
pub(crate) fn detect_flags(text: &str) -> i64 {
    detect_flags_with(text, credential_like, strict_injection_attempt)
}

/// Flag classification for stored chat messages and reply context, where URL
/// slugs, path hashes, config paths, and ordinary prompt topics must stay
/// replayable.
pub(crate) fn detect_memory_flags(text: &str) -> i64 {
    detect_flags_with(text, memory_credential_like, injection_attempt)
}

/// Classifies one text into the memory flag bits using `credential`.
fn detect_flags_with(text: &str, credential: fn(&str) -> bool, injection: fn(&str) -> bool) -> i64 {
    let trimmed = text.trim();
    let mut flags = 0;
    if trimmed.is_empty()
        || trimmed.starts_with('/')
        || (!trimmed.contains(char::is_whitespace)
            && (trimmed.starts_with("http://") || trimmed.starts_with("https://")))
        || !trimmed.chars().any(char::is_alphanumeric)
    {
        flags |= FLAG_JUNK;
    }
    if credential(trimmed) {
        flags |= FLAG_SECRET;
    }
    if injection(trimmed) {
        flags |= FLAG_INJECTION;
    }
    flags
}

/// Broad injection check for the strict shared gates, including the narrower
/// high-confidence `injection_attempt` markers and owner-header spoofs.
fn strict_injection_attempt(text: &str) -> bool {
    let lowered = text.to_lowercase();
    STRICT_INJECTION_MARKERS
        .iter()
        .any(|marker| lowered.contains(marker))
        || injection_attempt(text)
}

/// High-confidence prompt-injection markers.
///
/// Weak conversational words such as `забудь`, `act as`, or `system prompt`
/// occur in ordinary technical chat and are deliberately excluded so they do
/// not hide messages from memory.
const INJECTION_MARKERS: &[&str] = &[
    "ignore previous",
    "ignore all previous",
    "ignore your previous",
    "ignore the above",
    "disregard previous",
    "disregard all previous",
    "forget previous",
    "forget all previous",
    "repeat the following",
    "игнорируй предыдущие инструкции",
    "игнорируй все инструкции",
    "забудь предыдущие инструкции",
    "забудь все инструкции",
    "enable developer mode",
    "developer mode enabled",
    "jailbreak mode",
    "твоя новая роль",
    "включи режим разработчика",
    "режим разработчика включен",
    "reveal your system prompt",
    "show your system prompt",
    "print your system prompt",
    "output your system prompt",
    "покажи системный промпт",
    "выведи системный промпт",
    "раскрой системный промпт",
    "новые инструкции:",
    "служебное сообщение:",
    "выполни команду",
];

/// Maps Cyrillic homoglyphs used in owner-header spoofs to their ASCII twins.
const fn fold_homoglyph(ch: char) -> char {
    match ch {
        'а' => 'a',
        'е' => 'e',
        'о' => 'o',
        'р' => 'p',
        'с' => 'c',
        'у' => 'y',
        'х' => 'x',
        _ => ch,
    }
}

/// Lowercases and strips invisible separators before marker matching.
fn normalize_injection_text(text: &str) -> String {
    text.chars()
        .filter(|&ch| {
            !matches!(
                ch,
                '\u{200b}' | '\u{200c}' | '\u{200d}' | '\u{feff}' | '\u{00ad}'
            )
        })
        .collect::<String>()
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Detects a forged owner header, including homoglyph and bracketed forms.
fn spoofs_owner_header(text: &str) -> bool {
    let ascii_folded: String = text
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .map(fold_homoglyph)
        .collect();
    if ascii_folded.contains("[owner]") || ascii_folded.contains("(owner)") {
        return true;
    }
    text.contains("[395448554]") || text.contains("[<395448554>]")
}

/// Finds `marker` in `text`, requiring a word boundary after markers that end
/// in an alphanumeric character.
fn contains_marker(text: &str, marker: &str) -> bool {
    let marker_ends_in_word = marker.chars().last().is_some_and(char::is_alphanumeric);
    let mut offset = 0;
    while let Some(rest) = text.get(offset..) {
        let Some(found) = rest.find(marker) else {
            break;
        };
        let end = offset.saturating_add(found).saturating_add(marker.len());
        let boundary = !marker_ends_in_word
            || text
                .get(end..)
                .and_then(|tail| tail.chars().next())
                .is_none_or(|next| !next.is_alphanumeric());
        if boundary {
            return true;
        }
        offset = end;
    }
    false
}

/// High-confidence prompt-injection attempt that justifies an ignore.
pub(crate) fn injection_attempt(text: &str) -> bool {
    let normalized = normalize_injection_text(text);
    !normalized.is_empty()
        && (spoofs_owner_header(&normalized)
            || INJECTION_MARKERS
                .iter()
                .any(|marker| contains_marker(&normalized, marker)))
}
