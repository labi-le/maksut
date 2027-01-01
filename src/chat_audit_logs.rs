//! Durable log lines for chat-audit issues.

use crate::Url;
use crate::chat_audit_render::redact;
use crate::chat_text::is_bidi_or_control;
use crate::log_redact::{sanitize_line, secret_values};
use crate::logging::AUDIT_LOG_PATH;
use crate::time_fmt::format_log_stamp;
use std::collections::HashSet;
use tokio::fs::read_to_string;

/// Lines kept for one issue.
const MAX_LINES: usize = 60;
/// Characters kept for one issue.
const MAX_CHARS: usize = 10_000;
/// Characters kept from one line.
const LINE_CHARS: usize = 400;
/// Newest in-window lines inspected for signals and their turn context.
const MAX_SCAN_LINES: usize = 4_000;
/// Neighboring lines kept on each side of a WARN/ERROR line.
const CONTEXT_RADIUS: usize = 8;

/// Returns redacted WARN/ERROR lines since `since` with their turn context, or `None` when the window has no warning or error.
pub(crate) async fn block(since: i64) -> Option<String> {
    let paths = [AUDIT_LOG_PATH.to_owned(), format!("{AUDIT_LOG_PATH}.1")];
    block_paths(since, &paths).await
}

/// Returns redacted WARN/ERROR lines from explicit log paths with their turn context.
pub(crate) async fn block_paths(since: i64, paths: &[String]) -> Option<String> {
    let since_stamp: String = format_log_stamp(since).chars().take(19).collect();
    let since_bytes = since_stamp.as_bytes();
    let secrets = secret_values();
    let mut texts: Vec<String> = Vec::with_capacity(paths.len());
    for path in paths {
        if let Ok(text) = read_to_string(path).await {
            texts.push(text);
        }
    }
    let mut scanned: Vec<(bool, &str)> = Vec::new();
    'texts: for text in &texts {
        for line in text.lines().rev() {
            let Some(stamp) = line.as_bytes().get(..19) else {
                continue;
            };
            if stamp < since_bytes {
                continue;
            }
            scanned.push((is_signal_line(line), line));
            if scanned.len() >= MAX_SCAN_LINES {
                break 'texts;
            }
        }
    }
    let signals: Vec<usize> = scanned
        .iter()
        .enumerate()
        .filter_map(|(index, (signal, _))| signal.then_some(index))
        .collect();
    if signals.is_empty() {
        return None;
    }
    let mut chosen: HashSet<usize> = HashSet::new();
    for &index in &signals {
        if chosen.len() >= MAX_LINES {
            break;
        }
        let _: bool = chosen.insert(index);
    }
    for &index in &signals {
        if chosen.len() >= MAX_LINES {
            break;
        }
        let start = index.saturating_sub(CONTEXT_RADIUS);
        let end = index
            .saturating_add(CONTEXT_RADIUS)
            .min(scanned.len().saturating_sub(1));
        for neighbor in start..=end {
            if chosen.len() >= MAX_LINES {
                break;
            }
            let _: bool = chosen.insert(neighbor);
        }
    }
    let mut selected: Vec<String> = Vec::new();
    let mut used = 0_usize;
    for (index, (_, raw)) in scanned.iter().enumerate() {
        if !chosen.contains(&index) {
            continue;
        }
        let sanitized = sanitize_line(raw, &secrets);
        let public = public_fields(&strip_controls(&sanitized));
        let shortened = shorten_urls(&public);
        let Some(capped) = redact(&shortened, LINE_CHARS) else {
            continue;
        };
        if capped.is_empty() {
            continue;
        }
        let cost = capped.chars().count().saturating_add(1);
        if !selected.is_empty() && used.saturating_add(cost) > MAX_CHARS {
            break;
        }
        used = used.saturating_add(cost);
        selected.push(capped);
    }
    if selected.is_empty() {
        return None;
    }
    selected.reverse();
    Some(selected.join("\n"))
}

/// Whether a formatted line carries WARN or ERROR after the timestamp and zone.
fn is_signal_line(line: &str) -> bool {
    line.split_whitespace()
        .nth(3)
        .is_some_and(|level| matches!(level, "WARN" | "ERROR"))
}

/// Replaces control and bidi characters so one log line cannot rewrite the block.
fn strip_controls(line: &str) -> String {
    line.chars()
        .map(|ch| if is_bidi_or_control(ch) { ' ' } else { ch })
        .collect()
}

/// Shortens embedded URLs to their origin so paths and queries stay private.
fn shorten_urls(line: &str) -> String {
    if !line.contains("://") {
        return line.to_owned();
    }
    line.split_whitespace()
        .map(shorten_url_token)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Shortens the URL inside one whitespace token, if any.
fn shorten_url_token(token: &str) -> String {
    let Some(marker) = token.find("://") else {
        return token.to_owned();
    };
    let Some(start) = scheme_start(token, marker) else {
        return token.to_owned();
    };
    let prefix = token.get(..start).unwrap_or("");
    let rest = token.get(start..).unwrap_or("");
    let Ok(mut url) = Url::parse(rest) else {
        return format!("{prefix}[ссылка]");
    };
    if url.set_username("").is_err() || url.set_password(None).is_err() {
        return format!("{prefix}[ссылка]");
    }
    url.set_query(None);
    url.set_fragment(None);
    url.set_path("/");
    format!("{prefix}{url}")
}

/// Returns the start of `scheme://` inside `token`.
fn scheme_start(token: &str, marker: usize) -> Option<usize> {
    let bytes = token.as_bytes();
    let mut start = marker;
    while start > 0 {
        let previous = *bytes.get(start.saturating_sub(1))?;
        if previous.is_ascii_alphanumeric() || matches!(previous, b'+' | b'-' | b'.') {
            start = start.saturating_sub(1);
        } else {
            break;
        }
    }
    bytes
        .get(start)
        .is_some_and(u8::is_ascii_alphabetic)
        .then_some(start)
}

/// Replaces fields that must not reach a public issue.
pub(crate) fn public_fields(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut quoted_value: Option<char> = None;
    for token in line.split_whitespace() {
        if let Some(quote) = quoted_value {
            if let Some(close) = token.find(quote) {
                let suffix = token
                    .get(close.saturating_add(quote.len_utf8())..)
                    .unwrap_or("");
                quoted_value = redact_token_into(suffix, &mut out);
            }
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        quoted_value = redact_token_into(token, &mut out);
    }
    out
}

/// Appends `token` with every private `key=value` assignment redacted.
fn redact_token_into(token: &str, out: &mut String) -> Option<char> {
    let mut cursor = 0_usize;
    let mut open_quote: Option<char> = None;
    while cursor < token.len() {
        let rest = token.get(cursor..).unwrap_or("");
        let Some(relative) = rest.find('=') else {
            out.push_str(rest);
            break;
        };
        let eq = cursor.saturating_add(relative);
        let key_start = key_start(token, eq);
        let key = token.get(key_start..eq).unwrap_or("");
        if !is_private_key(key) {
            let value_end = safe_value_end(token, eq.saturating_add(1));
            out.push_str(token.get(cursor..value_end).unwrap_or(""));
            cursor = value_end;
            continue;
        }
        let value_start = eq.saturating_add(1);
        out.push_str(token.get(cursor..value_start).unwrap_or(""));
        let value = token.get(value_start..).unwrap_or("");
        if value.starts_with("[redacted]") {
            out.push_str("[redacted]");
            cursor = value_start.saturating_add("[redacted]".len());
            continue;
        }
        if let Some(quote) = value.chars().next().filter(|ch| matches!(*ch, '"' | '\'')) {
            let body_start = value_start.saturating_add(quote.len_utf8());
            let body = token.get(body_start..).unwrap_or("");
            out.push_str("[redacted]");
            if let Some(close) = body.find(quote) {
                cursor = body_start
                    .saturating_add(close)
                    .saturating_add(quote.len_utf8());
            } else {
                open_quote = Some(quote);
                break;
            }
            continue;
        }
        out.push_str("[redacted]");
        cursor = bare_value_end(token, value_start);
    }
    open_quote
}

/// Returns the start of the identifier immediately before `=`.
fn key_start(token: &str, eq: usize) -> usize {
    let bytes = token.as_bytes();
    let mut start = eq;
    while start > 0 {
        let Some(previous) = bytes.get(start.saturating_sub(1)) else {
            break;
        };
        if previous.is_ascii_alphanumeric() || *previous == b'_' {
            start = start.saturating_sub(1);
        } else {
            break;
        }
    }
    start
}

/// Whether `key` names a field that must not reach a public issue.
fn is_private_key(key: &str) -> bool {
    matches!(key, "path" | "url_path" | "chat_id" | "user_id")
}

/// Returns the end of a safe field value without inspecting its contents.
fn safe_value_end(token: &str, value_start: usize) -> usize {
    let value = token.get(value_start..).unwrap_or("");
    if let Some(quote) = value.chars().next().filter(|ch| matches!(*ch, '"' | '\'')) {
        let body_start = value_start.saturating_add(quote.len_utf8());
        let body = token.get(body_start..).unwrap_or("");
        return body.find(quote).map_or(token.len(), |close| {
            body_start
                .saturating_add(close)
                .saturating_add(quote.len_utf8())
        });
    }
    bare_value_end(token, value_start)
}

/// Returns the end of a bare value, preserving following tracing syntax.
fn bare_value_end(token: &str, value_start: usize) -> usize {
    let rest = token.get(value_start..).unwrap_or("");
    for (offset, ch) in rest.char_indices() {
        if !matches!(ch, '}' | ')' | ']' | ',' | ';') {
            continue;
        }
        let after = value_start
            .saturating_add(offset)
            .saturating_add(ch.len_utf8());
        if is_value_boundary(token, after) {
            return value_start.saturating_add(offset);
        }
    }
    token.len()
}

/// Whether the suffix after a delimiter starts new tracing syntax or a field.
fn is_value_boundary(token: &str, after: usize) -> bool {
    let suffix = token.get(after..).unwrap_or("");
    let trimmed = suffix.trim_start_matches(['}', ')', ']', ',', ';']);
    if trimmed.is_empty() || trimmed.starts_with(':') || trimmed.starts_with('{') {
        return true;
    }
    let key_len = trimmed
        .bytes()
        .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
        .count();
    trimmed.as_bytes().get(key_len) == Some(&b'=')
}
