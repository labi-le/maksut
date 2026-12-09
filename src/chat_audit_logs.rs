//! Durable log lines for chat-audit issues.

use crate::chat_audit_render::redact;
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
    let since_stamp: String = format_log_stamp(since).chars().take(19).collect();
    let since_bytes = since_stamp.as_bytes();
    let secrets = secret_values();
    let mut kept: Vec<String> = Vec::with_capacity(MAX_LINES);
    for path in [AUDIT_LOG_PATH.to_owned(), format!("{AUDIT_LOG_PATH}.1")] {
        if kept.len() >= MAX_LINES {
            break;
        }
        let Ok(text) = read_to_string(&path).await else {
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
            let public = public_fields(&sanitized);
            let Some(capped) = redact(&public, LINE_CHARS) else {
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

/// Replaces fields that must not reach a public issue.
pub(crate) fn public_fields(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    for (index, token) in line.split(' ').enumerate() {
        if index > 0 {
            out.push(' ');
        }
        if let Some((key, _)) = token.split_once('=')
            && matches!(key, "path" | "url_path" | "chat_id")
        {
            out.push_str(key);
            out.push_str("=[redacted]");
        } else {
            out.push_str(token);
        }
    }
    out
}
