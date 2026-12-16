//! Daily chat audit: reads one window of incidents and chat facts, asks the
//! model for reproducible user-visible problems, and queues each finding for
//! the host orchestrator.
//!
//! The audit never creates an issue itself. Findings travel through
//! `self-improve/inbox` with `source = "chat_audit"` and `auto_issue = true`;
//! the orchestrator owns `gh`, the `self-audit` label, and the defensive
//! duplicate check.

use crate::chat_audit_digest::Digest;
use crate::chat_audit_github::Lookup;
use crate::improve_audit::{ChatAuditTask, queue_chat_audit, queued_fingerprint};
use crate::improve_store::{atomic_write, read_json};
use crate::time_fmt::{format_day, hour};
use crate::usage::KIND_CHAT_AUDIT;
use crate::*;
use std::io;
use tokio::task::spawn_blocking;

/// How often the scheduler wakes up to compare the configured hour.
const CHECK_INTERVAL: Duration = Duration::from_secs(300);
/// Findings processed per run: bounds GitHub calls and public issues.
pub(crate) const MAX_FINDINGS_PER_RUN: usize = 20;
/// Audit progress written to `self-improve/audit/state.json`.
#[derive(Clone, Debug, Default)]
struct AuditState {
    /// Unix seconds of the last accepted run.
    last_run_at: i64,
    /// Display-zone date of the last accepted run.
    last_day: String,
}

/// Result of one run, rendered for `/audit`.
struct RunReport {
    /// Findings queued in the inbox.
    queued: usize,
    /// Existing issues extended with new artifacts.
    updated: usize,
    /// Findings skipped by a queue or GitHub fingerprint match.
    skipped: usize,
}

impl RunReport {
    /// One-line answer for the owner.
    fn summary(&self) -> String {
        format!(
            "аудит чата: поставлено {}, обновлено {}, пропущено {}",
            self.queued, self.updated, self.skipped
        )
    }
}

/// Scheduler task started next to the improvement notifier.
#[expect(
    clippy::infinite_loop,
    reason = "the daily scheduler runs for the process lifetime"
)]
pub(crate) async fn daily(cfg: Arc<Settings>) {
    let mut purge_day = String::new();
    let mut attempted_day = String::new();
    loop {
        let now = unix_now();
        let today = format_day(now);
        if today != purge_day {
            purge_incidents(&cfg).await;
            purge_day = today.clone();
        }
        let audit = &config().chat_audit;
        if due(audit.enabled, audit.hour, hour(now), &attempted_day, &today) {
            // A failed state write must not turn into one model call per tick.
            attempted_day = today;
            let report = run(&cfg, false).await;
            tracing::info!(reason = %report, "chat audit scheduled run finished");
        }
        time::sleep(CHECK_INTERVAL).await;
    }
}

/// Whether the scheduler should attempt the daily run now.
pub(crate) fn due(
    enabled: bool,
    configured_hour: u8,
    hour: u32,
    attempted_day: &str,
    today: &str,
) -> bool {
    enabled && hour == u32::from(configured_hour) && attempted_day != today
}

/// Applies incident retention even when the audit is disabled or never runs.
pub(crate) async fn purge_incidents(cfg: &Settings) {
    if let Err(error) = chat_incidents::purge(&cfg.database).await {
        tracing::warn!(%error, "chat incident retention failed");
    }
}

/// Handles `/audit` and `/audit force` for the owner.
pub(crate) async fn handle_command(
    bot: &Bot,
    message: &Message,
    cfg: &Settings,
    text: &str,
) -> bool {
    let Some(force) = audit_command(text, &cfg.bot_username) else {
        return false;
    };
    let owner = message
        .from
        .as_ref()
        .is_some_and(|user| user.id == cfg.owner_id);
    if !message.chat.is_private() || !owner {
        return true;
    }
    tracing::info!(force, "chat audit command recognized");
    let reply = run(cfg, force).await;
    let _sent: bool = rich_message::send_quiet_message(bot, message.chat.id, reply).await;
    true
}

/// Parses an `/audit` command, returning whether `force` was requested.
pub(crate) fn audit_command(text: &str, username: &str) -> Option<bool> {
    let mut parts = text.split_whitespace();
    let name = parts.next()?;
    let addressed = name == "/audit"
        || name
            .strip_prefix("/audit@")
            .is_some_and(|target| !target.is_empty() && target.eq_ignore_ascii_case(username));
    if !addressed {
        return None;
    }
    let force = parts.next().is_some_and(|word| word.trim() == "force");
    Some(force)
}

/// One prepared audit run: the checks that do not need the model already pass.
struct Prepared<'run> {
    /// Chat client that serves the audit completion.
    chat: &'run ChatConfig,
    /// Queue root.
    dir: PathBuf,
    /// Local date of this run.
    day: String,
    /// Unix cutoff for the lookback window.
    since: i64,
}

/// Checks the kill switches, day gate, and lookback before spending a call.
///
/// # Errors
///
/// Returns a user-facing skip reason when a switch, the day gate, or the model
/// client blocks the run.
async fn prepare_run(cfg: &Settings, force: bool) -> Result<Prepared<'_>, String> {
    let audit = &config().chat_audit;
    if !audit.enabled {
        return Err("аудит чата выключен".to_owned());
    }
    let dir = cfg.self_improve_dir.clone();
    let off_dir = dir.clone();
    let off = spawn_blocking(move || off_dir.join("off").exists())
        .await
        .unwrap_or(false);
    if off {
        return Err("самоулучшение выключено".to_owned());
    }
    let Some(chat) = cfg.chat.as_ref() else {
        return Err("LLM не настроен: аудит пропущен".to_owned());
    };
    let day = format_day(unix_now());
    let state_path = dir.join("audit").join("state.json");
    let load_path = state_path.clone();
    let state = load_state(load_path).await;
    tracing::debug!(last_run_at = state.last_run_at, "chat audit state loaded");
    if !force && state.last_day == day {
        return Err("аудит уже запускался сегодня".to_owned());
    }
    save_state(&state_path, &day).await;
    let since = unix_now().saturating_sub(
        i64::try_from(audit.lookback_hours.saturating_mul(3600)).unwrap_or(i64::MAX),
    );
    Ok(Prepared {
        chat,
        dir,
        day,
        since,
    })
}

/// Runs the audit once and returns a user-facing summary or skip reason.
pub(crate) async fn run(cfg: &Settings, force: bool) -> String {
    let prepared = match prepare_run(cfg, force).await {
        Ok(prepared) => prepared,
        Err(reason) => return reason,
    };
    let audit = &config().chat_audit;
    let (digest, logs) = match gated_digest(cfg, &prepared).await {
        Ok(gated) => gated,
        Err(reason) => return reason,
    };
    let reply = match chat_audit_llm::complete(prepared.chat, &digest.text, logs.as_deref()).await {
        Ok(reply) => reply,
        Err(error) => {
            tracing::warn!(reason = %error.reason(), "chat audit model call failed");
            return "аудит: модель не ответила".to_owned();
        }
    };
    let site = UsageSite {
        chat_id: ChatId(audit.chat_id),
        user_id: cfg.owner_id,
        author_name: "chat_audit".to_owned(),
    };
    site.record(
        &cfg.database,
        &prepared.chat.model,
        KIND_CHAT_AUDIT,
        reply.usage,
    )
    .await;
    let report = process_findings(
        cfg,
        reply.findings,
        &prepared.day,
        &prepared.dir,
        logs.as_deref(),
    )
    .await;
    report.summary()
}

/// Builds the digest and applies the empty-window and actionable-signal gates.
///
/// The sanitized WARN/ERROR block is loaded before the final gate so a
/// log-only failure can start the model call; the same block is reused as
/// issue evidence.
///
/// # Errors
///
/// Returns a user-facing skip reason when the digest is unreadable, empty, or
/// below the actionable-signal threshold.
async fn gated_digest(
    cfg: &Settings,
    prepared: &Prepared<'_>,
) -> Result<(Digest, Option<String>), String> {
    let digest = match chat_audit_digest::build_digest(cfg, prepared.since).await {
        Ok(digest) => digest,
        Err(error) => {
            tracing::warn!(%error, "chat audit digest failed");
            return Err("аудит: не смог прочитать данные".to_owned());
        }
    };
    let logs = chat_audit_logs::block(prepared.since).await;
    if let Some(reason) = gate_skip(&digest, logs.as_deref(), config().chat_audit.min_incidents) {
        return Err(reason.to_owned());
    }
    Ok((digest, logs))
}

/// Whether this window has enough actionable evidence to spend a model call.
pub(crate) fn gate_skip(
    digest: &Digest,
    logs: Option<&str>,
    min_incidents: usize,
) -> Option<&'static str> {
    let has_logs = logs.is_some_and(|block| !block.is_empty());
    if !digest.has_data && !has_logs {
        return Some("аудит: нет данных за окно");
    }
    let min = i64::try_from(min_incidents).unwrap_or(i64::MAX);
    if digest.burst || has_logs || digest.actionable() >= min {
        None
    } else {
        Some("аудит: сигналов меньше порога")
    }
}

/// Truncates a model answer to the per-run safety bound.
pub(crate) fn cap_findings(
    mut findings: Vec<chat_audit_llm::Finding>,
) -> Vec<chat_audit_llm::Finding> {
    if findings.len() <= MAX_FINDINGS_PER_RUN {
        return findings;
    }
    let dropped = findings.len().saturating_sub(MAX_FINDINGS_PER_RUN);
    tracing::warn!(dropped, "chat audit findings capped");
    findings.truncate(MAX_FINDINGS_PER_RUN);
    findings
}

/// Deduplicates and queues every finding from one model answer.
async fn process_findings(
    cfg: &Settings,
    findings: Vec<chat_audit_llm::Finding>,
    day: &str,
    dir: &Path,
    logs: Option<&str>,
) -> RunReport {
    let mut report = RunReport {
        queued: 0,
        updated: 0,
        skipped: 0,
    };
    for mut finding in cap_findings(findings) {
        let Some(title) = chat_audit_render::issue_title(&finding.title) else {
            tracing::warn!("chat audit finding skipped: title withheld");
            report.skipped = report.skipped.saturating_add(1);
            continue;
        };
        finding.title = title;
        let module_hint = format!("{}|{}", finding.root_cause, finding.fingerprint_hint);
        let fingerprint =
            chat_audit_render::fingerprint(&finding.severity, &finding.symptom, &module_hint);
        let body = chat_audit_render::issue_body(&finding, &fingerprint, logs);
        let token = github_tools::token_from_env();
        match chat_audit_github::lookup(
            &config().github,
            token.as_deref(),
            &fingerprint,
            &finding.artifacts,
            day,
        )
        .await
        {
            Ok(lookup) => {
                if !apply_lookup(&mut report, &lookup) {
                    continue;
                }
            }
            Err(reason) => tracing::warn!(%reason, "chat audit dedupe skipped"),
        }
        apply_queue(
            &mut report,
            queue_finding(dir, cfg, &finding, &fingerprint, &body, day).await,
        );
    }
    report
}

/// Folds one duplicate lookup into the report; returns whether to queue.
fn apply_lookup(report: &mut RunReport, lookup: &Lookup) -> bool {
    match lookup {
        Lookup::NotFound => true,
        Lookup::Unchanged(number) => {
            tracing::debug!(issue = *number, "chat audit duplicate unchanged");
            report.skipped = report.skipped.saturating_add(1);
            false
        }
        Lookup::Updated(number) => {
            tracing::info!(issue = *number, "chat audit duplicate extended");
            report.updated = report.updated.saturating_add(1);
            false
        }
    }
}

/// Folds one queue write into the report.
fn apply_queue(report: &mut RunReport, queued: io::Result<bool>) {
    match queued {
        Ok(true) => report.queued = report.queued.saturating_add(1),
        Ok(false) => report.skipped = report.skipped.saturating_add(1),
        Err(error) => tracing::warn!(%error, "chat audit queue write failed"),
    }
}

/// Writes one finding unless an active queue entry already carries it.
///
/// # Errors
///
/// Returns an I/O error when the queue file cannot be written or the blocking
/// task is cancelled.
async fn queue_finding(
    dir: &Path,
    cfg: &Settings,
    finding: &chat_audit_llm::Finding,
    fingerprint: &str,
    body: &str,
    day: &str,
) -> io::Result<bool> {
    let dir_owned = dir.to_owned();
    let fingerprint_owned = fingerprint.to_owned();
    let body_owned = body.to_owned();
    let day_owned = day.to_owned();
    let owner = cfg.owner_id;
    let source_chat_id = config().chat_audit.chat_id;
    let severity = finding.severity.clone();
    let title = finding.title.clone();
    let symptom = finding.symptom.clone();
    let artifacts = finding.artifacts.clone();
    spawn_blocking(move || {
        if queued_fingerprint(&dir_owned, &fingerprint_owned) {
            return Ok(false);
        }
        queue_chat_audit(&ChatAuditTask {
            dir: &dir_owned,
            owner,
            source_chat_id,
            fingerprint: &fingerprint_owned,
            severity: &severity,
            title: &title,
            symptom: &symptom,
            body: &body_owned,
            artifacts: &artifacts,
            day: &day_owned,
        })
        .map(|_id| true)
    })
    .await
    .unwrap_or_else(|error| {
        Err(io::Error::other(format!(
            "audit queue task failed: {error}"
        )))
    })
}

/// Reads the last run marker, treating a missing or invalid file as unset.
async fn load_state(path: PathBuf) -> AuditState {
    let stored = spawn_blocking(move || read_json(&path))
        .await
        .ok()
        .flatten();
    let Some(saved) = stored else {
        return AuditState::default();
    };
    AuditState {
        last_run_at: saved
            .get("last_run_at")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        last_day: saved
            .get("last_day")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
    }
}

/// Marks the current local day as attempted so the five-minute loop does not
/// spend a second model call.
async fn save_state(path: &Path, day: &str) {
    let value = serde_json::json!({
        "last_run_at": unix_now(),
        "last_day": day,
    });
    let file = path.to_owned();
    let bytes = value.to_string().into_bytes();
    match spawn_blocking(move || atomic_write(&file, &bytes)).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => tracing::warn!(%error, "chat audit state write failed"),
        Err(error) => tracing::warn!(%error, "chat audit state task failed"),
    }
}
