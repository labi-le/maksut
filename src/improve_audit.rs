//! Queue writer for automatic chat-audit findings.
//!
//! The orchestrator treats `source = "chat_audit"` with `auto_issue = true` as
//! the only task that may create an issue without an owner button. The id
//! carries the fingerprint and the display day, so a failed run does not block
//! the next day's retry.

use crate::chat_audit_render::MAX_BODY_CHARS;
use crate::improve_store::{ID_ALLOC, atomic_write, id_taken, read_json, truncate_chars};
use crate::time_fmt::format_issue_time;
use crate::*;
use serde_json::json;
use std::io;
use std::sync::PoisonError;

/// Goal cap enforced by the orchestrator's `valid_task`.
const ORCHESTRATOR_GOAL_MAX: usize = 2000;

/// Effective goal cap: never above what the orchestrator accepts.
pub(crate) fn goal_limit(configured: usize) -> usize {
    configured.min(ORCHESTRATOR_GOAL_MAX)
}

/// One automatic chat-audit finding queued for the host orchestrator.
pub(crate) struct ChatAuditTask<'task> {
    /// Queue root.
    pub dir: &'task Path,
    /// Owner the finding is attributed to.
    pub owner: UserId,
    /// Chat the audit read.
    pub source_chat_id: i64,
    /// Stable 16..=64 hex fingerprint.
    pub fingerprint: &'task str,
    /// `p0`, `p1`, or `p2`.
    pub severity: &'task str,
    /// Issue title.
    pub title: &'task str,
    /// One-paragraph user-visible symptom.
    pub symptom: &'task str,
    /// Rendered issue body.
    pub body: &'task str,
    /// Artifacts used to recognise a repeated failure.
    pub artifacts: &'task [String],
    /// Display day `YYYY-MM-DD` of the audit run.
    pub day: &'task str,
}

/// Queues one chat-audit finding with a stable per-day id.
///
/// # Errors
///
/// Returns an error when the fingerprint, severity, or body is invalid, or the
/// queue file cannot be written.
pub(crate) fn queue_chat_audit(task: &ChatAuditTask<'_>) -> io::Result<String> {
    if task.fingerprint.len() < 16
        || task.fingerprint.len() > 64
        || !task
            .fingerprint
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid audit fingerprint",
        ));
    }
    if !matches!(task.severity, "p0" | "p1" | "p2") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid audit severity",
        ));
    }
    if task.body.chars().count() > MAX_BODY_CHARS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "audit body is too long",
        ));
    }
    let goal = truncate_chars(
        &format!("[{}] {}\n\n{}", task.severity, task.title, task.symptom),
        goal_limit(config().improve.goal_max_chars),
    );
    let short: String = task.fingerprint.chars().take(16).collect();
    let date = task.day.replace('-', "");
    let base = format!("audit-{short}-{date}");
    let _guard = ID_ALLOC.lock().unwrap_or_else(PoisonError::into_inner);
    let id = next_named_id(task.dir, &base);
    let created_at = unix_now();
    let value = json!({
        "id": &id,
        "requested_by": task.owner.0,
        "chat_id": 0_i64,
        "source_chat_id": task.source_chat_id,
        "proposed_by": task.owner.0,
        "title": task.title,
        "goal": goal,
        "source": "chat_audit",
        "auto_issue": true,
        "severity": task.severity,
        "fingerprint": task.fingerprint,
        "body": task.body,
        "artifacts": task.artifacts,
        "created_at": created_at,
        "display_time": format_issue_time(created_at),
    });
    atomic_write(
        &task.dir.join("inbox").join(format!("{id}.json")),
        value.to_string().as_bytes(),
    )?;
    Ok(id)
}

/// Allocates `base`, then `base-2`, `base-3`, up to the timestamp fallback.
fn next_named_id(dir: &Path, base: &str) -> String {
    for n in 1_i32..=99_i32 {
        let candidate = if n == 1_i32 {
            base.to_owned()
        } else {
            format!("{base}-{n}")
        };
        if !id_taken(dir, &candidate) {
            return candidate;
        }
    }
    format!("{base}-{}", unix_now())
}

/// Reports whether an active queue entry already carries `fingerprint`.
///
/// Inbox entries count as active; outbox entries count only while the
/// orchestrator has not finished with them.
pub(crate) fn queued_fingerprint(dir: &Path, fingerprint: &str) -> bool {
    let active_status = |status: &str| matches!(status, "proposed" | "issue_created");
    for (stage, status_checked) in [("inbox", false), ("outbox", true)] {
        let Ok(entries) = fs::read_dir(dir.join(stage)) else {
            continue;
        };
        for path in entries.filter_map(Result::ok).map(|entry| entry.path()) {
            let Some(value) = read_json(&path) else {
                continue;
            };
            if value.get("fingerprint").and_then(Value::as_str) != Some(fingerprint) {
                continue;
            }
            if !status_checked {
                return true;
            }
            let status = value.get("status").and_then(Value::as_str).unwrap_or("");
            if active_status(status) {
                return true;
            }
        }
    }
    false
}
