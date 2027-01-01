//! Durable log lines for chat-audit issues.

use crate::Url;
use crate::chat_audit_render::redact;
use crate::chat_text::is_bidi_or_control;
use crate::log_redact::{sanitize_line, secret_values};
use crate::logging::{AUDIT_LOG_PATH, AUDIT_TURN_LOG_PATH};
use crate::time_fmt::format_log_stamp;
use core::cmp::Ordering;
use core::mem;
use std::collections::HashSet;
use tokio::fs::read_to_string;

/// Lines kept for one issue.
const MAX_LINES: usize = 60;
/// Characters kept for one issue.
const MAX_CHARS: usize = 10_000;
/// Characters kept from one line.
const LINE_CHARS: usize = 400;
/// Neighboring lines kept on each side of a WARN/ERROR line.
const CONTEXT_RADIUS: usize = 8;

/// Returns redacted WARN/ERROR lines since `since` with their turn context, or `None` when the window has no warning or error.
pub(crate) async fn block(since: i64) -> Option<String> {
    let signal_paths = durable_paths(AUDIT_LOG_PATH);
    let turn_paths = durable_paths(AUDIT_TURN_LOG_PATH);
    block_logs(since, &signal_paths, &turn_paths).await
}

/// Returns the current and rotated path for one durable log.
fn durable_paths(base: &str) -> [String; 2] {
    [base.to_owned(), format!("{base}.1")]
}

/// Returns redacted WARN/ERROR lines from the signal log merged with the full-turn log.
pub(crate) async fn block_logs(
    since: i64,
    signal_paths: &[String],
    turn_paths: &[String],
) -> Option<String> {
    let since_stamp = since_stamp(since);
    let secrets = secret_values();
    let signal_texts = read_texts(signal_paths).await;
    let turn_texts = read_texts(turn_paths).await;
    let signal_lines = window_lines(&signal_texts, since_stamp.as_bytes());
    let turn_lines = window_lines(&turn_texts, since_stamp.as_bytes());
    select_block(&merge_lines(turn_lines, signal_lines), &secrets)
}

/// Builds the 19-character timestamp prefix used for window filtering.
fn since_stamp(since: i64) -> String {
    format_log_stamp(since).chars().take(19).collect()
}

/// Reads existing files among `paths`, ignoring missing or unreadable ones.
async fn read_texts(paths: &[String]) -> Vec<String> {
    let mut texts = Vec::with_capacity(paths.len());
    for path in paths {
        if let Ok(text) = read_to_string(path).await {
            texts.push(text);
        }
    }
    texts
}

/// Returns lines in `texts` at or after `since_bytes`, newest first.
fn window_lines<'text>(texts: &'text [String], since_bytes: &[u8]) -> Vec<&'text str> {
    let mut lines = Vec::new();
    for text in texts {
        for line in text.lines().rev() {
            let Some(stamp) = line.as_bytes().get(..19) else {
                continue;
            };
            if stamp < since_bytes {
                continue;
            }
            lines.push(line);
        }
    }
    lines
}

/// Returns the 19-character timestamp prefix of a formatted log line.
fn line_stamp(line: &str) -> &str {
    line.get(..19).unwrap_or("")
}

/// Merges newest-first turn and signal lines, dropping duplicate warnings from the signal log.
fn merge_lines<'text>(
    turn_lines: Vec<&'text str>,
    signal_lines: Vec<&'text str>,
) -> Vec<(bool, &'text str)> {
    let mut merged = Vec::with_capacity(turn_lines.len().saturating_add(signal_lines.len()));
    let mut turns = turn_lines.into_iter().peekable();
    let mut signals = signal_lines.into_iter().peekable();
    loop {
        let turn = turns.peek().copied();
        let signal = signals.peek().copied();
        match (turn, signal) {
            (Some(turn_line), Some(signal_line)) => {
                let turn_stamp = line_stamp(turn_line);
                let signal_stamp = line_stamp(signal_line);
                match signal_stamp.cmp(turn_stamp) {
                    Ordering::Greater => {
                        if let Some(line) = signals.next() {
                            merged.push((is_signal_line(line), line));
                        }
                    }
                    Ordering::Less => {
                        if let Some(line) = turns.next() {
                            merged.push((is_signal_line(line), line));
                        }
                    }
                    Ordering::Equal => {
                        let stamp = turn_stamp;
                        let mut turn_group: Vec<&'text str> = Vec::new();
                        while let Some(line) = turns.peek().copied() {
                            if line_stamp(line) != stamp {
                                break;
                            }
                            let Some(next) = turns.next() else {
                                break;
                            };
                            merged.push((is_signal_line(next), next));
                            turn_group.push(next);
                        }
                        let turn_set: HashSet<&str> = turn_group.into_iter().collect();
                        while let Some(line) = signals.peek().copied() {
                            if line_stamp(line) != stamp {
                                break;
                            }
                            let Some(next) = signals.next() else {
                                break;
                            };
                            if !turn_set.contains(next) {
                                merged.push((is_signal_line(next), next));
                            }
                        }
                    }
                }
            }
            (Some(_), None) => {
                if let Some(line) = turns.next() {
                    merged.push((is_signal_line(line), line));
                }
            }
            (None, Some(_)) => {
                if let Some(line) = signals.next() {
                    merged.push((is_signal_line(line), line));
                }
            }
            (None, None) => break,
        }
    }
    merged
}

/// Selects warnings with neighboring turn context, renders them and caps the block.
fn select_block(scanned: &[(bool, &str)], secrets: &[String]) -> Option<String> {
    let signals: Vec<usize> = scanned
        .iter()
        .enumerate()
        .filter_map(|(index, (signal, _))| signal.then_some(index))
        .collect();
    if signals.is_empty() {
        return None;
    }
    // Keep every signal when they fit, then spend the remaining lines on context.
    // A dense signal window reserves space so context is not starved.
    let context_window = CONTEXT_RADIUS.saturating_mul(2).saturating_add(1);
    let signal_limit = if signals.len() >= MAX_LINES {
        MAX_LINES.saturating_sub(context_window)
    } else {
        signals.len()
    };
    let mut chosen: HashSet<usize> = HashSet::new();
    for &index in signals.iter().take(signal_limit) {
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
    let mut rendered: Vec<(usize, bool, String)> = Vec::new();
    for (index, (signal, raw)) in scanned.iter().enumerate() {
        if !chosen.contains(&index) {
            continue;
        }
        let sanitized = sanitize_line(raw, secrets);
        let public = public_fields(&strip_controls(&sanitized));
        let shortened = shorten_urls(&public);
        let Some(capped) = redact(&shortened, LINE_CHARS) else {
            continue;
        };
        if capped.is_empty() {
            continue;
        }
        rendered.push((index, *signal, capped));
    }
    let mut kept: HashSet<usize> = HashSet::new();
    let mut used = 0_usize;
    for want_signal in [true, false] {
        for (index, signal, text) in &rendered {
            if *signal != want_signal {
                continue;
            }
            let cost = text.chars().count().saturating_add(1);
            if used.saturating_add(cost) > MAX_CHARS {
                continue;
            }
            used = used.saturating_add(cost);
            let _: bool = kept.insert(*index);
        }
    }
    let mut selected: Vec<&str> = rendered
        .iter()
        .filter(|(index, _, _)| kept.contains(index))
        .map(|(_, _, text)| text.as_str())
        .collect();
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
    key_words(key).iter().any(|word| {
        matches!(
            word.as_str(),
            "id" | "ids"
                | "path"
                | "paths"
                | "file"
                | "files"
                | "filename"
                | "filenames"
                | "dir"
                | "dirs"
                | "directory"
                | "directories"
                | "folder"
                | "folders"
                | "url"
                | "urls"
                | "uri"
                | "uris"
        )
    })
}

/// Splits a field key into lowercase words at separators and camelCase boundaries.
fn key_words(key: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut previous_lower = false;
    for ch in key.chars() {
        if ch.is_ascii_uppercase() && previous_lower && !word.is_empty() {
            words.push(mem::take(&mut word));
        }
        if ch.is_ascii_alphanumeric() {
            word.push(ch.to_ascii_lowercase());
            previous_lower = ch.is_ascii_lowercase() || ch.is_ascii_digit();
        } else {
            if !word.is_empty() {
                words.push(mem::take(&mut word));
            }
            previous_lower = false;
        }
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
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
