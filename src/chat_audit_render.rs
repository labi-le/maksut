//! Deterministic rendering for chat-audit findings: fingerprints, redacted
//! issue bodies, and comment chunks.
//!
//! The model never writes an issue body directly. Every field it returns is
//! redacted here before it can reach a public repository.

use crate::Url;
use crate::chat_audit_llm::Finding;
use crate::improve_store::truncate_chars;
use crate::log_sanitize::text::sanitize_text_redacted;
use crate::media_cache::hex_lower;
use crate::memory::{FLAG_INJECTION, FLAG_SECRET};
use crate::memory_guard::detect_flags;
use sha2::{Digest as _, Sha256};

/// Character cap for one rendered issue body.
pub(crate) const MAX_BODY_CHARS: usize = 20_000;
/// Character cap for an issue title.
pub(crate) const TITLE_CHARS: usize = 70;
/// Longest quote allowed in a finding field.
const FIELD_CHARS: usize = 4000;
/// Longest artifact line quoted in a follow-up comment.
const ARTIFACT_CHARS: usize = 300;
/// Telegram-independent comment chunk size accepted by GitHub.
const COMMENT_CHARS: usize = 1900;
/// Placeholder for a field that carried a secret or an injection attempt.
const WITHHELD: &str = "[скрыто: секрет или инъекция]";

/// Stable 16-hex fingerprint for one finding.
pub(crate) fn fingerprint(severity: &str, symptom: &str, module_hint: &str) -> String {
    let normalized_severity = match severity {
        "p0" => "critical",
        "p1" => "major",
        "p2" => "minor",
        other => other,
    };
    let normalized = normalize(&format!("{normalized_severity}|{symptom}|{module_hint}"));
    let digest = Sha256::digest(normalized.as_bytes());
    let hex = hex_lower(digest.as_ref());
    hex.chars().take(16).collect()
}

/// Lowercases text and drops digits and punctuation so message ids and counts
/// do not change the fingerprint of the same failure.
fn normalize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pending_space = false;
    for ch in text.chars().flat_map(char::to_lowercase) {
        if ch.is_alphanumeric() && !ch.is_ascii_digit() {
            if pending_space && !out.is_empty() {
                out.push(' ');
            }
            out.push(ch);
            pending_space = false;
        } else {
            pending_space = pending_space || !out.is_empty();
        }
    }
    out
}

/// Redacts a finding title before it can become a public issue title.
pub(crate) fn issue_title(title: &str) -> Option<String> {
    let redacted = redact(title, TITLE_CHARS)?;
    (!redacted.is_empty()).then_some(redacted)
}

/// Redacts one field and caps it, or returns `None` when it looks like a
/// credential or an instruction aimed at the model.
pub(crate) fn redact(text: &str, limit: usize) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Some(String::new());
    }
    if detect_flags(trimmed) & (FLAG_SECRET | FLAG_INJECTION) != 0 {
        return None;
    }
    let redacted: Vec<String> = redact_phones(trimmed)
        .split_whitespace()
        .map(redact_token)
        .collect();
    let sanitized = sanitize_text_redacted(&redacted.join(" "), limit);
    let capped: String = sanitized.chars().take(limit).collect();
    Some(capped.trim().to_owned())
}

/// Redacts one whitespace token: handles, query parameters, and phone numbers.
fn redact_token(token: &str) -> String {
    let trimmed = token.trim_matches(|ch: char| {
        matches!(
            ch,
            ',' | ';' | ':' | '.' | '!' | '?' | '«' | '»' | '"' | '\'' | '(' | ')' | '[' | ']'
        )
    });
    if trimmed.starts_with('@') && trimmed.chars().count() > 1 {
        return "@user".to_owned();
    }
    if let Some((prefix, url_part)) = split_http(trimmed) {
        let cleaned = Url::parse(url_part).map_or_else(
            |_| "[ссылка]".to_owned(),
            |mut url| {
                let _username: Result<(), ()> = url.set_username("");
                let _password: Result<(), ()> = url.set_password(None);
                url.set_query(None);
                url.set_fragment(None);
                url.to_string()
            },
        );
        return format!("{prefix}{cleaned}");
    }
    if is_phone_like(trimmed) {
        return "[номер]".to_owned();
    }
    token.to_owned()
}

/// Splits a token at an embedded HTTP(S) URL, ignoring the scheme case.
fn split_http(token: &str) -> Option<(&str, &str)> {
    let lower = token.to_ascii_lowercase();
    let start = ["https://", "http://"]
        .iter()
        .filter_map(|scheme| lower.find(scheme))
        .min()?;
    let prefix = token.get(..start)?;
    if prefix
        .chars()
        .next_back()
        .is_some_and(char::is_alphanumeric)
    {
        return None;
    }
    Some((prefix, token.get(start..)?))
}

/// Appends one whitespace-separated word to a redacted string.
fn push_word(out: &mut String, word: &str) {
    if !out.is_empty() {
        out.push(' ');
    }
    out.push_str(word);
}

/// Replaces a phone number spread over several whitespace tokens.
fn redact_phones(text: &str) -> String {
    let mut out = String::new();
    let mut pending = String::new();
    let flush = |target: &mut String, buffer: &mut String| {
        if buffer.is_empty() {
            return;
        }
        if digit_count(buffer) >= 10 {
            push_word(target, "[номер]");
        } else {
            push_word(target, buffer);
        }
        buffer.clear();
    };
    for word in text.split_whitespace() {
        if is_phone_part(word) {
            if !pending.is_empty() {
                pending.push(' ');
            }
            pending.push_str(word);
        } else {
            flush(&mut out, &mut pending);
            push_word(&mut out, word);
        }
    }
    flush(&mut out, &mut pending);
    out
}

/// Reports whether a token can be one piece of a phone number.
fn is_phone_part(word: &str) -> bool {
    let trimmed = word.trim_matches(|ch: char| matches!(ch, ',' | ';' | ':' | '.' | '!' | '?'));
    !trimmed.is_empty()
        && digit_count(trimmed) > 0
        && trimmed
            .chars()
            .all(|ch| ch.is_ascii_digit() || matches!(ch, '+' | '-' | '(' | ')'))
}

/// Digits in one token or phone fragment.
fn digit_count(token: &str) -> usize {
    token.chars().filter(char::is_ascii_digit).count()
}

/// Reports whether a token is a long digit run with phone punctuation.
fn is_phone_like(token: &str) -> bool {
    let mut digits = 0_usize;
    for ch in token.chars() {
        if ch.is_ascii_digit() {
            digits = digits.saturating_add(1);
            continue;
        }
        if !matches!(ch, '+' | '-' | '(' | ')' | ' ') {
            return false;
        }
    }
    digits >= 10
}

/// Renders the issue body from a finding, in the fixed section order.
pub(crate) fn issue_body(finding: &Finding, fingerprint: &str, log_block: Option<&str>) -> String {
    let mut body = String::new();
    for (heading, value) in [
        ("Что происходит", finding.symptom.as_str()),
        ("Доказательства", finding.evidence.as_str()),
        ("Причина", finding.root_cause.as_str()),
        ("Что сделать", finding.fix.as_str()),
        ("Тесты", finding.tests.as_str()),
        ("Критерии приёмки", finding.acceptance.as_str()),
    ] {
        body.push_str("## ");
        body.push_str(heading);
        body.push_str("\n\n");
        body.push_str(&redact(value, FIELD_CHARS).unwrap_or_else(|| WITHHELD.to_owned()));
        body.push_str("\n\n");
    }
    body.push_str("self-audit-fingerprint: ");
    body.push_str(fingerprint);
    body.push('\n');
    if let Some(logs) = log_block.filter(|block| !block.is_empty()) {
        body.push_str("\n## Логи (WARN/ERROR)\n\n");
        body.push_str(logs);
        body.push('\n');
    }
    truncate_chars(&body, MAX_BODY_CHARS)
}

/// Builds follow-up comment chunks for artifacts that are not on the issue yet.
pub(crate) fn comment_chunks(date: &str, artifacts: &[String]) -> Vec<String> {
    let header = format!("## Аудит {date}: новые артефакты\n\n");
    let mut chunks = Vec::new();
    let mut current = header.clone();
    for artifact in artifacts {
        let Some(line) = redact(artifact, ARTIFACT_CHARS) else {
            continue;
        };
        if line.is_empty() {
            continue;
        }
        let entry = format!("- {line}\n");
        if current
            .chars()
            .count()
            .saturating_add(entry.chars().count())
            > COMMENT_CHARS
        {
            chunks.push(current.trim_end().to_owned());
            current = format!("## Аудит {date}: новые артефакты (продолжение)\n\n");
        }
        current.push_str(&entry);
    }
    if current.trim() != header.trim() {
        chunks.push(current.trim_end().to_owned());
    }
    chunks
}
