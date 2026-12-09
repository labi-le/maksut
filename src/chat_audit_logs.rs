//! Durable log lines for chat-audit issues.

extern crate alloc;

use crate::chat_audit_render::redact;
use crate::log_redact::{sanitize_line, secret_values};
use crate::logging::AUDIT_LOG_PATH;
use crate::time_fmt::format_log_stamp;
use alloc::collections::VecDeque;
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
    let secrets = secret_values();
    let mut kept: VecDeque<String> = VecDeque::new();
    for path in [format!("{AUDIT_LOG_PATH}.1"), AUDIT_LOG_PATH.to_owned()] {
        let Ok(text) = read_to_string(&path).await else {
            continue;
        };
        for line in text.lines() {
            let stamp: String = line.chars().take(19).collect();
            if stamp.len() < 19 || stamp.as_str() < since_stamp.as_str() {
                continue;
            }
            let sanitized = sanitize_line(line, &secrets);
            let Some(capped) = redact(&sanitized, LINE_CHARS) else {
                continue;
            };
            if capped.is_empty() {
                continue;
            }
            kept.push_back(capped);
            while kept.len() > MAX_LINES {
                let _dropped = kept.pop_front();
            }
        }
    }
    if kept.is_empty() {
        return None;
    }
    let mut selected: Vec<String> = Vec::new();
    let mut used = 0_usize;
    for line in kept.iter().rev() {
        let cost = line.chars().count().saturating_add(1);
        if !selected.is_empty() && used.saturating_add(cost) > MAX_CHARS {
            break;
        }
        used = used.saturating_add(cost);
        selected.push(line.clone());
    }
    selected.reverse();
    Some(selected.join("\n"))
}
