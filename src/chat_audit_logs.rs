//! Durable log lines for chat-audit issues.

use crate::Url;
use crate::chat_audit_render::redact;
use crate::chat_text::is_bidi_or_control;
use crate::log_redact::{sanitize_line, secret_values};
use crate::logging::AUDIT_LOG_PATH;
use crate::time_fmt::format_log_stamp;
use tokio::fs::read_to_string;

/// Lines kept for one issue.
const MAX_LINES: usize = 40;
/// Characters kept for one issue.
const MAX_CHARS: usize = 6_000;
/// Characters kept from one line.
const LINE_CHARS: usize = 300;

/// Returns redacted WARN/ERROR lines since `since`, or `None`.
pub(crate) async fn block(since: i64) -> Option<String> {
    let paths = [AUDIT_LOG_PATH.to_owned(), format!("{AUDIT_LOG_PATH}.1")];
    block_paths(since, &paths).await
}

/// Returns redacted WARN/ERROR lines from explicit log paths.
pub(crate) async fn block_paths(since: i64, paths: &[String]) -> Option<String> {
    let since_stamp: String = format_log_stamp(since).chars().take(19).collect();
    let since_bytes = since_stamp.as_bytes();
    let secrets = secret_values();
    let mut kept: Vec<String> = Vec::with_capacity(MAX_LINES);
    for path in paths {
        if kept.len() >= MAX_LINES {
            break;
        }
        let Ok(text) = read_to_string(path).await else {
            continue;
        };
        for line in text.lines().rev() {
            let Some(stamp) = line.as_bytes().get(..19) else {
                continue;
            };
            if stamp < since_bytes {
                continue;
            }
            let sanitized = sanitize_line(line, &secrets);
            let public = public_fields(&strip_controls(&sanitized));
            let shortened = shorten_urls(&public);
            let Some(capped) = redact(&shortened, LINE_CHARS) else {
                continue;
            };
            if capped.is_empty() {
                continue;
            }
            kept.push(capped);
            if kept.len() >= MAX_LINES {
                break;
            }
        }
    }
    if kept.is_empty() {
        return None;
    }
    let mut selected: Vec<&str> = Vec::new();
    let mut used = 0_usize;
    for line in &kept {
        let cost = line.chars().count().saturating_add(1);
        if !selected.is_empty() && used.saturating_add(cost) > MAX_CHARS {
            break;
        }
        used = used.saturating_add(cost);
        selected.push(line);
    }
    selected.reverse();
    Some(selected.join("\n"))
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
            if token.ends_with(quote) {
                quoted_value = None;
            }
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        match redacted_field(token) {
            Some((field, quote)) => {
                out.push_str(&field);
                quoted_value = quote;
            }
            None => out.push_str(token),
        }
    }
    out
}

/// Redacts one `key=value` token whose key names a private field.
fn redacted_field(token: &str) -> Option<(String, Option<char>)> {
    let (key, value) = token.split_once('=')?;
    let key_name = key
        .rsplit(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
        .next()?;
    if !matches!(key_name, "path" | "url_path" | "chat_id" | "user_id") {
        return None;
    }
    let prefix = token.get(..key.len().saturating_add(1))?;
    let quote = value.chars().next().filter(|ch| matches!(*ch, '"' | '\''));
    let open_quote = quote.filter(|_| !(value.len() > 1 && value.ends_with(quote.unwrap_or('"'))));
    let tail = if quote.is_some() {
        ""
    } else {
        trailing_delimiters(value)
    };
    let mut out = String::with_capacity(prefix.len().saturating_add(9).saturating_add(tail.len()));
    out.push_str(prefix);
    out.push_str("[redacted]");
    out.push_str(tail);
    Some((out, open_quote))
}

/// Keeps structural punctuation that followed a redacted value.
fn trailing_delimiters(value: &str) -> &str {
    let end = value.trim_end_matches(['}', ')', ']', ',', ';']).len();
    value.get(end..).unwrap_or("")
}
