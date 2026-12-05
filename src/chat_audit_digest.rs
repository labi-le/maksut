//! Bounded digest over incidents, chat facts, download failures, and usage.
//!
//! Every user-facing string is redacted before it enters the digest. The block
//! is wrapped in `<chat_digest type="data">` so the prompt can treat it as
//! untrusted data.

use crate::chat_incidents::{IncidentExample, IncidentGroup};
use crate::memory_guard::detect_flags;
use crate::*;
use sqlx::query_as;

/// Rows read per chat-fact query; the digest is capped far below this.
const SAMPLE_ROWS: i64 = 1000;
/// Quotes kept in the digest.
const QUOTE_CHARS: usize = 120;
/// Markers that turn a user message after a bot reply into a soft hint.
const COMPLAINTS: &[&str] = &[
    "не может",
    "не разобрал",
    "не смог",
    "тупит",
    "не работает",
    "ошибка",
    "сломал",
    "не отвечает",
];

/// One built digest and the facts the gate needs.
pub(crate) struct Digest {
    /// `<chat_digest type="data">` block sent to the model.
    pub text: String,
    /// Whether an unanswered-address burst was found.
    pub burst: bool,
    /// Incident rows counted in the window.
    pub incidents: i64,
    /// Whether any incident, fact, failure, or usage row entered the digest.
    pub has_data: bool,
}

/// Closing boundary that must always survive the budget.
const CLOSE_TAG: &str = "</chat_digest>\n";

/// Builds the bounded digest sent to the model.
///
/// # Errors
///
/// Returns the SQLite error when a window query fails.
pub(crate) async fn build_digest(cfg: &Settings, since: i64) -> Result<Digest, sqlx::Error> {
    build_digest_with_cap(cfg, since, config().chat_audit.max_digest_chars).await
}

/// Builds the digest for an explicit character cap.
///
/// # Errors
///
/// Returns the SQLite error when a window query fails.
pub(crate) async fn build_digest_with_cap(
    cfg: &Settings,
    since: i64,
    cap: usize,
) -> Result<Digest, sqlx::Error> {
    let audit = &config().chat_audit;
    // The closing tag is appended below, outside this content budget.
    let max = cap
        .saturating_sub(128)
        .saturating_sub(CLOSE_TAG.chars().count());
    let mut text = String::new();
    let mut used = 0_usize;
    push(&mut text, &mut used, "<chat_digest type=\"data\">\n", max);
    let groups = chat_incidents::summary(&cfg.database, audit.chat_id, since).await?;
    let incidents: i64 = groups.iter().map(|group| group.count).sum();
    if !groups.is_empty() {
        push(&mut text, &mut used, "## инциденты\n", max);
        for group in &groups {
            push_group(&mut text, &mut used, group, max);
        }
    }
    let facts = chat_facts(cfg, since).await?;
    if !facts.bot_empty.is_empty() {
        push(
            &mut text,
            &mut used,
            "## сообщения бота без результата\n",
            max,
        );
        for (message_id, created_at) in &facts.bot_empty {
            push(
                &mut text,
                &mut used,
                &format!("- message_id={message_id} at {}\n", utc_stamp(*created_at)),
                max,
            );
        }
    }
    if !facts.undescribed.is_empty() {
        push(&mut text, &mut used, "## фото без описания\n", max);
        for (message_id, created_at) in &facts.undescribed {
            push(
                &mut text,
                &mut used,
                &format!("- message_id={message_id} at {}\n", utc_stamp(*created_at)),
                max,
            );
        }
    }
    if !facts.bursts.is_empty() {
        push(&mut text, &mut used, "## серии обращений без ответа\n", max);
        for burst in &facts.bursts {
            push(&mut text, &mut used, &format!("- {burst}\n"), max);
        }
    }
    if !facts.complaints.is_empty() {
        push(&mut text, &mut used, "## жалобы (hint)\n", max);
        for complaint in &facts.complaints {
            push(&mut text, &mut used, &format!("- {complaint}\n"), max);
        }
    }
    let failures = download_failures(cfg, since).await?;
    if !failures.is_empty() {
        push(&mut text, &mut used, "## download_failures\n", max);
        for (host, stage, count) in &failures {
            push(
                &mut text,
                &mut used,
                &format!("- {stage} {host} x{count}\n"),
                max,
            );
        }
    }
    let usage = llm_usage(cfg, since).await?;
    let has_data = !groups.is_empty()
        || !facts.bot_empty.is_empty()
        || !facts.undescribed.is_empty()
        || !facts.bursts.is_empty()
        || !facts.complaints.is_empty()
        || !failures.is_empty()
        || usage.is_some();
    if let Some(line) = &usage {
        push(&mut text, &mut used, "## llm_usage\n", max);
        push(&mut text, &mut used, &format!("- {line}\n"), max);
    }
    text.push_str(CLOSE_TAG);
    Ok(Digest {
        text,
        burst: !facts.bursts.is_empty(),
        incidents,
        has_data,
    })
}

/// Appends one digest line while the character budget allows it.
fn push(text: &mut String, used: &mut usize, line: &str, max: usize) {
    let cost = line.chars().count();
    if used.saturating_add(cost) > max {
        return;
    }
    text.push_str(line);
    *used = used.saturating_add(cost);
}

/// Appends one incident kind with its examples.
fn push_group(text: &mut String, used: &mut usize, group: &IncidentGroup, max: usize) {
    push(
        text,
        used,
        &format!("- {}: {}\n", group.kind, group.count),
        max,
    );
    for example in &group.examples {
        push(text, used, &format_example(example), max);
    }
}

/// Renders one incident example without user text.
fn format_example(example: &IncidentExample) -> String {
    let detail = chat_audit_render::redact(&example.detail, QUOTE_CHARS).unwrap_or_default();
    format!(
        "  - message_id={} at {} {}\n",
        example.message_id,
        utc_stamp(example.created_at),
        escape_digest(&detail)
    )
}

/// Escapes angle brackets so quoted text cannot close the data wrapper.
fn escape_digest(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Facts gathered from stored chat messages.
struct ChatFacts {
    /// Bot messages with no text and no media.
    bot_empty: Vec<(i64, i64)>,
    /// Photos the vision model never described.
    undescribed: Vec<(i64, i64)>,
    /// Bursts of three or more bot-addressed messages without a reply.
    bursts: Vec<String>,
    /// Complaints that follow a bot reply; hints, never evidence.
    complaints: Vec<String>,
}

/// Collects bounded chat facts for the digest.
///
/// # Errors
///
/// Returns the SQLite error when a window query fails.
async fn chat_facts(cfg: &Settings, since: i64) -> Result<ChatFacts, sqlx::Error> {
    let chat_id = config().chat_audit.chat_id;
    let bot_empty: Vec<(Option<i64>, i64)> = query_as(
        "SELECT m.message_id, m.created_at FROM chat_messages m \
         LEFT JOIN chat_media c ON c.chat_id = m.chat_id AND c.message_id = m.message_id \
         WHERE m.chat_id = ? AND m.created_at >= ? AND m.role = 'assistant' \
           AND (trim(m.text) = '' OR m.text = '[вложение]') AND c.message_id IS NULL \
         ORDER BY m.id DESC LIMIT 20",
    )
    .bind(chat_id)
    .bind(since)
    .fetch_all(&cfg.database)
    .await?;
    let undescribed: Vec<(i64, i64)> = query_as(
        "SELECT c.message_id, c.created_at FROM chat_media c \
         JOIN chat_media_blobs b ON b.sha256 = c.storage_key \
         WHERE c.chat_id = ? AND c.created_at >= ? AND b.kind = 'photo' \
           AND b.description = '' AND b.described_at = 0 \
         ORDER BY c.created_at DESC LIMIT 20",
    )
    .bind(chat_id)
    .bind(since)
    .fetch_all(&cfg.database)
    .await?;
    let mut rows: Vec<(i64, i64, String, Option<i64>, String)> = query_as(
        "SELECT id, author_id, role, message_id, text FROM chat_messages \
         WHERE chat_id = ? AND created_at >= ? \
           AND (flags & ?) = 0 AND (flags & ?) = 0 \
         ORDER BY id DESC LIMIT ?",
    )
    .bind(chat_id)
    .bind(since)
    .bind(FLAG_FORGOTTEN)
    .bind(FLAG_IGNORED)
    .bind(SAMPLE_ROWS)
    .fetch_all(&cfg.database)
    .await?;
    // The scan walks the window in arrival order, so reverse the newest-first
    // page instead of reading the oldest `SAMPLE_ROWS` of a busy chat.
    rows.reverse();
    let (bursts, complaints) = scan_rows(&rows, &cfg.bot_username);
    Ok(ChatFacts {
        bot_empty: bot_empty
            .into_iter()
            .map(|(message_id, created_at)| (message_id.unwrap_or(0), created_at))
            .collect(),
        undescribed,
        bursts,
        complaints,
    })
}

/// Walks recent messages for bot-addressed bursts and post-reply complaints.
pub(crate) fn scan_rows(
    rows: &[(i64, i64, String, Option<i64>, String)],
    bot_username: &str,
) -> (Vec<String>, Vec<String>) {
    let mention = format!("@{}", bot_username.to_ascii_lowercase());
    let mut bursts = Vec::new();
    let mut complaints = Vec::new();
    let mut previous_assistant = false;
    let mut run_author = 0_i64;
    let mut run_ids: Vec<i64> = Vec::new();
    for row in rows {
        let (_, author_id, role, message_id, text) = row;
        if role.as_str() == "assistant" {
            previous_assistant = true;
            run_author = 0;
            run_ids.clear();
            continue;
        }
        let wants_bot = text.to_ascii_lowercase().contains(&mention);
        if previous_assistant
            && COMPLAINTS.iter().any(|marker| text.contains(marker))
            && let Some(quote) = chat_audit_render::redact(text, QUOTE_CHARS)
            && detect_flags(text) & (FLAG_SECRET | FLAG_INJECTION) == 0
        {
            complaints.push(format!(
                "message_id={} после ответа: {}",
                message_id.unwrap_or(0),
                escape_digest(&quote)
            ));
        }
        previous_assistant = false;
        if wants_bot && (*author_id == run_author || run_ids.is_empty()) {
            run_author = *author_id;
            run_ids.push(message_id.unwrap_or(0));
            if run_ids.len() == 3 {
                bursts.push(format!(
                    "user:{author_id} -> message_id={}",
                    run_ids
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(",")
                ));
            }
        } else {
            run_author = if wants_bot { *author_id } else { 0 };
            run_ids.clear();
            if wants_bot {
                run_ids.push(message_id.unwrap_or(0));
            }
        }
    }
    (bursts, complaints)
}

/// Aggregates download failures without path or query.
///
/// # Errors
///
/// Returns the SQLite error when the aggregate query fails.
async fn download_failures(
    cfg: &Settings,
    since: i64,
) -> Result<Vec<(String, String, i64)>, sqlx::Error> {
    let cutoff = iso_stamp(since);
    query_as(
        "SELECT url_host, stage, COUNT(*) FROM download_failures \
         WHERE created_at >= ? GROUP BY url_host, stage \
         ORDER BY COUNT(*) DESC LIMIT 20",
    )
    .bind(cutoff)
    .fetch_all(&cfg.database)
    .await
}

/// One aggregate line for the window's model usage.
///
/// # Errors
///
/// Returns the SQLite error when a usage query fails.
async fn llm_usage(cfg: &Settings, since: i64) -> Result<Option<String>, sqlx::Error> {
    let totals: (i64, i64, i64, i64) = query_as(
        "SELECT COUNT(*), COALESCE(SUM(cost_microdollars), 0), \
                COALESCE(SUM(input_tokens), 0), COALESCE(SUM(output_tokens), 0) \
         FROM llm_usage WHERE created_at >= ?",
    )
    .bind(since)
    .fetch_one(&cfg.database)
    .await?;
    if totals.0 == 0 {
        return Ok(None);
    }
    let p95: Option<i64> = query_as::<_, (i64,)>(
        "SELECT cost_microdollars FROM llm_usage WHERE created_at >= ? \
         ORDER BY cost_microdollars LIMIT 1 OFFSET \
         (SELECT MAX((COUNT(*) * 95) / 100 - 1, 0) FROM llm_usage WHERE created_at >= ?)",
    )
    .bind(since)
    .bind(since)
    .fetch_optional(&cfg.database)
    .await?
    .map(|(value,)| value);
    Ok(Some(format!(
        "calls={} cost_microdollars={} p95_cost={} input_tokens={} output_tokens={}",
        totals.0,
        totals.1,
        p95.unwrap_or(0),
        totals.2,
        totals.3
    )))
}

/// Unix seconds as a UTC timestamp, or the raw number when conversion fails.
fn utc_stamp(seconds: i64) -> String {
    chrono::DateTime::from_timestamp(seconds, 0).map_or_else(
        || seconds.to_string(),
        |time| time.format("%Y-%m-%d %H:%M").to_string(),
    )
}

/// Unix seconds in the ISO shape stored by `download_failures`.
fn iso_stamp(seconds: i64) -> String {
    chrono::DateTime::from_timestamp(seconds, 0).map_or_else(
        || "1970-01-01T00:00:00.000Z".to_owned(),
        |time| time.format("%Y-%m-%dT%H:%M:%S.000Z").to_string(),
    )
}
