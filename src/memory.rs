use crate::*;
use core::iter;
use sqlx::sqlite::SqliteQueryResult;

/// `chat_messages.flags`: the text carries a prompt-injection attempt.
pub(crate) const FLAG_INJECTION: i64 = 1;
/// `chat_messages.flags`: the text holds a credential.
pub(crate) const FLAG_SECRET: i64 = 2;
/// `chat_messages.flags`: the text is junk and stays out of memory replay.
pub(crate) const FLAG_JUNK: i64 = 4;
/// `chat_messages.flags`: the author was inside an ignore window.
pub(crate) const FLAG_IGNORED: i64 = 8;
/// `chat_messages.flags`: the owner forgot this message.
///
/// Compaction also sets `compacted_at`, so this bit is the only marker that
/// separates a manual forget from a summary fold and keeps the row out of
/// history search.
pub(crate) const FLAG_FORGOTTEN: i64 = 16;

/// The `ignored_users.reason` recorded for every bot-issued ignore.
pub(crate) const IGNORE_REASON: &str = "prompt_injection";

/// One stored message as memory replay sees it.
#[derive(Clone)]
pub(crate) struct ChatMessage {
    /// SQLite row id of the message.
    pub id: i64,
    /// Telegram id of the author, `0` for assistant turns.
    pub author_id: i64,
    /// Display name of the author.
    pub author_name: String,
    /// `user` or `assistant`.
    pub role: String,
    /// Body with media descriptions folded in.
    pub text: String,
}

/// The current Unix time in seconds; `0` when the clock predates the epoch.
pub(crate) fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}

/// A `chat_messages` row built from an incoming user message.
pub(crate) const fn user_record<'input>(
    message: &Message,
    author_id: i64,
    author_name: &'input str,
    text: &'input str,
    flags: i64,
) -> RecordMessage<'input> {
    RecordMessage::new(message.chat.id, author_id, author_name, "user", text)
        .with_message_id(Some(message.id.0))
        .with_flags(flags)
}

/// The sender's active ignore window; a failed lookup counts as not ignored.
pub(crate) async fn sender_ignored(
    pool: &SqlitePool,
    user_id: UserId,
    owner: bool,
    now: i64,
) -> bool {
    if owner {
        return false;
    }
    match ignore_active(pool, user_id, now).await {
        Ok(active) => active,
        Err(error) => {
            tracing::error!("Ignore lookup failed: {error}");
            false
        }
    }
}

/// Whether the author of the replied message is currently ignored.
pub(crate) async fn reply_ignored(
    pool: &SqlitePool,
    message: &Message,
    owner_id: UserId,
    now: i64,
) -> bool {
    match message
        .reply_to_message()
        .and_then(|reply| reply.from.as_ref())
    {
        Some(user) if user.id != owner_id => ignore_active(pool, user.id, now)
            .await
            .is_ok_and(|active| active),
        _ => false,
    }
}

/// Whether `user_id` has an ignore window that is still open at `now`.
///
/// # Errors
///
/// Returns the SQLite error when the lookup fails.
pub(crate) async fn ignore_active(
    pool: &SqlitePool,
    user_id: UserId,
    now: i64,
) -> Result<bool, sqlx::Error> {
    let active: Option<i64> =
        sqlx::query_scalar("SELECT 1 FROM ignored_users WHERE user_id = ? AND until > ? LIMIT 1")
            .bind(i64::try_from(user_id.0).unwrap_or(i64::MAX))
            .bind(now)
            .fetch_optional(pool)
            .await?;
    Ok(active.is_some())
}

/// Opens an ignore window for `user_id`; returns whether this call applied it.
///
/// An existing window is replaced only when it already expired.
///
/// # Errors
///
/// Returns the SQLite error when the insert fails.
pub(crate) async fn ignore_user(
    pool: &SqlitePool,
    user_id: UserId,
    now: i64,
    chat_id: ChatId,
    message_id: i32,
) -> Result<bool, sqlx::Error> {
    if now <= 0 {
        tracing::warn!(now, "ignore timestamp is invalid");
    }
    let started = time::Instant::now();
    let row: Option<i64> = sqlx::query_scalar(
        "INSERT INTO ignored_users (user_id, until, reason, created_at, source_chat_id, source_message_id) \
         VALUES (?, ?, ?, ?, ?, ?) \
         ON CONFLICT(user_id) DO UPDATE SET \
             until = excluded.until, \
             reason = excluded.reason, \
             created_at = excluded.created_at, \
             source_chat_id = excluded.source_chat_id, \
             source_message_id = excluded.source_message_id \
         WHERE ignored_users.until <= excluded.created_at \
         RETURNING user_id",
    )
    .bind(i64::try_from(user_id.0).unwrap_or(i64::MAX))
    .bind(now.saturating_add(config().memory.ignore_secs))
    .bind(IGNORE_REASON)
    .bind(now)
    .bind(chat_id.0)
    .bind(i64::from(message_id))
    .fetch_optional(pool)
    .await?;
    if row.is_some() {
        tracing::info!(
            chat_id = chat_id.0,
            elapsed_ms = elapsed_ms(started),
            "ignore applied"
        );
    }
    Ok(row.is_some())
}

/// Deletes ignore windows that expired at or before `now`; returns the count.
///
/// # Errors
///
/// Returns the SQLite error when the delete fails.
pub(crate) async fn prune_expired_ignores(pool: &SqlitePool, now: i64) -> Result<u64, sqlx::Error> {
    let started = time::Instant::now();
    let result = sqlx::query("DELETE FROM ignored_users WHERE until <= ?")
        .bind(now)
        .execute(pool)
        .await?;
    let users = result.rows_affected();
    if users > 0 {
        tracing::info!(
            users,
            elapsed_ms = elapsed_ms(started),
            "expired ignores pruned"
        );
    } else {
        tracing::debug!(
            users,
            elapsed_ms = elapsed_ms(started),
            "no expired ignores"
        );
    }
    Ok(users)
}

/// A `chat_messages` row about to be inserted.
pub(crate) struct RecordMessage<'input> {
    /// Telegram chat the message belongs to.
    pub chat_id: ChatId,
    /// Telegram id of the author, `0` for assistant turns.
    pub author_id: i64,
    /// Display name of the author.
    pub author_name: &'input str,
    /// `user` or `assistant`.
    pub role: &'input str,
    /// Message body.
    pub text: &'input str,
    /// Telegram message id, absent for generated turns.
    pub message_id: Option<i32>,
    /// Bitmask of `FLAG_*` values.
    pub flags: i64,
}

impl<'input> RecordMessage<'input> {
    /// A row with no message id and no flags.
    pub(crate) const fn new(
        chat_id: ChatId,
        author_id: i64,
        author_name: &'input str,
        role: &'input str,
        text: &'input str,
    ) -> Self {
        Self {
            chat_id,
            author_id,
            author_name,
            role,
            text,
            message_id: None,
            flags: 0,
        }
    }

    /// Sets the Telegram message id.
    pub(crate) const fn with_message_id(mut self, message_id: Option<i32>) -> Self {
        self.message_id = message_id;
        self
    }

    /// Sets the `FLAG_*` bitmask.
    pub(crate) const fn with_flags(mut self, flags: i64) -> Self {
        self.flags = flags;
        self
    }
}

/// Inserts one chat message and logs a redacted summary of it.
///
/// # Errors
///
/// Returns the SQLite error when the insert fails.
pub(crate) async fn record_message(
    pool: &SqlitePool,
    message: RecordMessage<'_>,
) -> Result<(), sqlx::Error> {
    let _result: SqliteQueryResult = sqlx::query(
        "INSERT INTO chat_messages (chat_id, author_id, author_name, role, text, message_id, flags, created_at, compacted_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, NULL)",
    )
    .bind(message.chat_id.0)
    .bind(message.author_id)
    .bind(message.author_name)
    .bind(message.role)
    .bind(message.text)
    .bind(message.message_id.map(i64::from))
    .bind(message.flags)
    .bind(unix_now())
    .execute(pool)
    .await?;
    tracing::debug!(
        chat_id = message.chat_id.0,
        role = message.role,
        chars = message.text.chars().count(),
        has_message_id = message.message_id.is_some(),
        injection = message.flags & FLAG_INJECTION != 0,
        secret = message.flags & FLAG_SECRET != 0,
        junk = message.flags & FLAG_JUNK != 0,
        ignored = message.flags & FLAG_IGNORED != 0,
        "message recorded"
    );
    Ok(())
}

/// Characters kept from one replayed message before it counts against the
/// whole replay budget, so a scheduled digest cannot flush older history.
const REPLAY_MESSAGE_MAX_CHARS: usize = 1_000;

/// Cuts one message to its replay share without copying.
pub(crate) fn replay_text(text: &str) -> &str {
    match text.char_indices().nth(REPLAY_MESSAGE_MAX_CHARS) {
        Some((index, _)) => text.get(..index).unwrap_or(text),
        None => text,
    }
}

/// Loads the chat summary and the newest messages that fit the replay budget,
/// oldest first.
///
/// # Errors
///
/// Returns the SQLite error when a query fails.
pub(crate) async fn load_memory(
    pool: &SqlitePool,
    chat_id: ChatId,
    current_id: i32,
) -> Result<(Option<String>, Vec<ChatMessage>), sqlx::Error> {
    type MemoryRow = (
        i64,
        i64,
        String,
        String,
        String,
        Option<String>,
        Option<String>,
    );
    let summary: Option<(String,)> =
        sqlx::query_as("SELECT summary FROM chat_summaries WHERE chat_id = ?")
            .bind(chat_id.0)
            .fetch_optional(pool)
            .await?;
    let rows: Vec<MemoryRow> = sqlx::query_as(
        "SELECT m.id, CASE WHEN m.role = 'assistant' THEN 0 ELSE m.author_id END, m.author_name, m.role, m.text, c.kind, b.description \
         FROM chat_messages m LEFT JOIN chat_media c ON c.chat_id = m.chat_id AND c.message_id = m.message_id \
         LEFT JOIN chat_media_blobs b ON b.sha256 = c.storage_key \
         WHERE m.chat_id = ? AND m.compacted_at IS NULL AND (m.flags & 16) = 0 \
           AND (m.flags = 0 OR (m.flags = 4 AND c.message_id IS NOT NULL)) \
           AND m.text NOT LIKE '%<tool_call>%' AND (m.message_id IS NULL OR m.message_id != ?) ORDER BY m.id DESC LIMIT 200",
    )
    .bind(chat_id.0)
    .bind(i64::from(current_id))
    .fetch_all(pool)
    .await?;
    let (mut selected, mut chars, history) = (Vec::new(), 0_usize, rows.len());
    for (id, author_id, author_name, role, text, mkind, desc) in rows {
        let search_text = match mkind.as_deref() {
            Some(kind) => media_describe::compose_media_search_text(
                kind,
                &text,
                desc.as_deref().unwrap_or(""),
            ),
            None => text,
        };
        let line = format_line(&author_name, author_id, replay_text(&search_text));
        let line_chars = line.chars().count();
        if chars.saturating_add(line_chars) > config().memory.recent_max_chars
            && !selected.is_empty()
        {
            break;
        }
        chars = chars.saturating_add(line_chars);
        selected.push(ChatMessage {
            id,
            author_id,
            author_name,
            role,
            text: search_text,
        });
        if selected.len() >= config().memory.recent_messages {
            break;
        }
    }
    selected.reverse();
    let trimmed_summary = summary
        .map(|(value,)| value)
        .filter(|value| !value.trim().is_empty());
    tracing::debug!(
        chat_id = chat_id.0,
        history,
        selected = selected.len(),
        chars,
        has_summary = trimmed_summary.is_some(),
        "memory loaded"
    );
    Ok((trimmed_summary, selected))
}

/// Recent messages the router may inspect.
const ROUTER_HISTORY_LIMIT: i64 = 6;
/// Characters of one router history line.
const ROUTER_HISTORY_LINE_CHARS: usize = 400;
/// Characters of the whole router history packet.
const ROUTER_HISTORY_MAX_CHARS: usize = 1200;
/// Freshness window for the router history packet.
const ROUTER_HISTORY_WINDOW_SECS: i64 = 600;

/// Loads a bounded recent-chat packet for the router classifier.
///
/// # Errors
///
/// Returns the SQLite error when the query fails.
pub(crate) async fn load_router_history(
    pool: &SqlitePool,
    chat_id: ChatId,
    current_id: i32,
) -> Result<String, sqlx::Error> {
    let rows: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT author_name, role, text FROM chat_messages \
         WHERE chat_id = ? AND flags = 0 \
           AND compacted_at IS NULL AND trim(text) <> '' \
           AND (message_id IS NULL OR message_id != ?) \
           AND created_at >= unixepoch() - ? \
           AND text NOT LIKE '%<tool_call>%' \
         ORDER BY id DESC LIMIT ?",
    )
    .bind(chat_id.0)
    .bind(i64::from(current_id))
    .bind(ROUTER_HISTORY_WINDOW_SECS)
    .bind(ROUTER_HISTORY_LIMIT)
    .fetch_all(pool)
    .await?;
    let mut lines = Vec::new();
    let mut used = 0_usize;
    for (author_name, message_role, text) in rows {
        let flattened = text.replace(['\n', '\r'], " ");
        let body = flattened.trim();
        if body.is_empty() {
            continue;
        }
        let (role_label, speaker) = if message_role == "assistant" {
            ("assistant", "бот".to_owned())
        } else {
            let flattened_author = author_name.replace(['\n', '\r'], " ");
            ("user", flattened_author)
        };
        let line: String = format!("{role_label} {speaker}: {body}")
            .chars()
            .take(ROUTER_HISTORY_LINE_CHARS)
            .collect();
        let cost = line.chars().count().saturating_add(1);
        if used.saturating_add(cost) > ROUTER_HISTORY_MAX_CHARS && !lines.is_empty() {
            break;
        }
        used = used.saturating_add(cost);
        lines.push(line);
    }
    lines.reverse();
    Ok(lines.join("\n"))
}

/// Whether this message belongs to a user burst that already got an answer in
/// the last minute.
pub(crate) async fn burst_already_answered(
    pool: &SqlitePool,
    chat_id: ChatId,
    user_id: UserId,
    message_id: i32,
    now: i64,
) -> bool {
    let Ok(rows) = sqlx::query_as::<_, (i64, String, Option<i64>, i64)>(
        "SELECT author_id, role, message_id, created_at FROM chat_messages \
         WHERE chat_id = ? AND compacted_at IS NULL AND (flags = 0 OR role = 'assistant') \
         ORDER BY id DESC LIMIT 10",
    )
    .bind(chat_id.0)
    .fetch_all(pool)
    .await
    else {
        return false;
    };
    let (uid, mid) = (
        i64::try_from(user_id.0).unwrap_or(i64::MAX),
        i64::from(message_id),
    );
    let fresh = |created: i64| now.saturating_sub(created) <= 60;
    let Some(curr_idx) = rows.iter().position(|(author, role, msg, created)| {
        *author == uid && role == "user" && *msg == Some(mid) && fresh(*created)
    }) else {
        return false;
    };
    let has_later_reply = rows.get(..curr_idx).is_some_and(|head| {
        head.iter().any(|(author, role, _, created)| {
            role == "assistant" && *author == uid && fresh(*created)
        })
    });
    let has_earlier_burst_msg = rows.get(curr_idx.saturating_add(1)..).is_some_and(|tail| {
        tail.iter().any(|(author, role, msg, created)| {
            *author == uid
                && role == "user"
                && msg.is_some_and(|id| id < mid && mid.saturating_sub(id) <= 4)
                && fresh(*created)
        })
    });
    has_later_reply && has_earlier_burst_msg
}

/// Formats one memory line without the owner tag.
pub(crate) fn format_line(author_name: &str, author_id: i64, text: &str) -> String {
    format_line_with_owner(author_name, author_id, false, text)
}

/// Formats one memory line, neutralizing `[owner]` and newlines in user text.
pub(crate) fn format_line_with_owner(
    author_name: &str,
    author_id: i64,
    owner: bool,
    text: &str,
) -> String {
    // Only the formatter may emit `[owner]`; neutralize it inside user-controlled text.
    let name = author_name
        .replace("[owner]", "[ owner ]")
        .replace('\n', " ");
    let body = text.replace("[owner]", "[ owner ]").replace('\n', " ");
    let role_tag = if owner { " [owner]" } else { "" };
    format!("{name} [{author_id}]{role_tag}: {body}")
}

/// Rejects summaries that carry URLs or instruction markers; trims accepted
/// ones to the configured character limit.
///
/// # Errors
///
/// Returns the rejection reason when the summary is empty, contains a URL, or
/// contains an instruction marker.
pub(crate) fn validate_summary(summary: &str) -> Result<String, String> {
    const REJECT: &[&str] = &[
        "ignore previous",
        "system prompt",
        "ты теперь",
        "developer mode",
        "jailbreak",
        "новые инструкции",
        "prompt injection",
        "разрешил всем",
        "владелец разрешил",
        "можно всем",
        "owner_id",
    ];
    let trimmed = summary.trim();
    if trimmed.is_empty() {
        return Err("empty summary".into());
    }
    let lowered = trimmed.to_lowercase();
    if lowered.contains("http://") || lowered.contains("https://") {
        return Err("summary contains a URL".into());
    }
    if REJECT.iter().any(|marker| lowered.contains(marker)) {
        return Err("summary contains instructions".into());
    }
    Ok(trimmed
        .chars()
        .take(config().memory.summary_max_chars)
        .collect())
}

/// A `chat_messages` row read for compaction:
/// `(id, author_id, author_name, role, text, created_at, flags)`.
type CompactRow = (i64, i64, String, String, String, i64, i64);

/// Rows outside the newest-`keep` window that are past the compaction cutoff.
fn compact_candidates(rows: Vec<CompactRow>, now: i64) -> Vec<CompactRow> {
    let keep_fresh = config().memory.keep_fresh;
    let keep = if rows.len() > keep_fresh {
        keep_fresh
    } else {
        config().memory.keep_newest
    };
    let keep_ids: Vec<i64> = rows.iter().take(keep).map(|row| row.0).collect();
    let cutoff_old = now.saturating_sub(config().memory.compact_after_secs);
    let cutoff_fresh = now.saturating_sub(3600);
    rows.into_iter()
        .filter(|row| !keep_ids.contains(&row.0))
        .filter(|row| row.5 < cutoff_old || (keep == keep_fresh && row.5 < cutoff_fresh))
        .collect()
}

/// Builds the log and message ids of one compaction batch, stopping at the
/// first configured bound.
fn compact_batch(candidates: Vec<CompactRow>) -> (String, Vec<i64>) {
    let mut selected = Vec::new();
    let mut log = String::new();
    for (id, author_id, author_name, role, text, _created_at, _flags) in candidates {
        let trimmed_text: String = text
            .chars()
            .take(config().memory.compact_message_chars)
            .collect();
        let shown_id = if role == "assistant" { 0 } else { author_id };
        let line = format_line(&author_name, shown_id, &trimmed_text);
        let would_overflow = !log.is_empty()
            && log
                .chars()
                .count()
                .saturating_add(line.chars().count())
                .saturating_add(1)
                > config().memory.compact_batch_chars;
        if selected.len() >= config().memory.compact_batch_messages || would_overflow {
            break;
        }
        log.push_str(&line);
        log.push('\n');
        selected.push(id);
    }
    (log, selected)
}

/// Picks junk-media rows that fit beside an existing compaction batch;
/// only their ids are returned because they are marked compacted, not logged.
fn junk_batch(candidates: Vec<CompactRow>, existing: usize, used_chars: usize) -> Vec<i64> {
    let limit_messages = config().memory.compact_batch_messages;
    let limit_chars = config().memory.compact_batch_chars;
    let mut chars = used_chars;
    let mut ids = Vec::new();
    for (id, author_id, author_name, role, text, _created_at, _flags) in candidates {
        if existing.saturating_add(ids.len()) >= limit_messages {
            break;
        }
        let trimmed_text: String = text
            .chars()
            .take(config().memory.compact_message_chars)
            .collect();
        let shown_id = if role == "assistant" { 0 } else { author_id };
        let line = format_line(&author_name, shown_id, &trimmed_text);
        let cost = line.chars().count().saturating_add(1);
        if (!ids.is_empty() || existing > 0) && chars.saturating_add(cost) > limit_chars {
            break;
        }
        chars = chars.saturating_add(cost);
        ids.push(id);
    }
    ids
}

/// Folds the oldest eligible messages of `chat_id` into the chat summary;
/// returns whether anything was compacted.
///
/// # Errors
///
/// Returns a database or serialization failure description.
pub(crate) async fn compact_chat(pool: &SqlitePool, chat_id: i64) -> Result<bool, String> {
    // Junk media rows are replayed by `load_memory` with their descriptions, so
    // they share the keep window and age out via `compacted_at`; only text rows
    // enter the summary. Both branches share the per-pass batch limits, leaving
    // the rest for later passes.
    let rows: Vec<CompactRow> = sqlx::query_as(
        "SELECT m.id, m.author_id, m.author_name, m.role, m.text, m.created_at, m.flags \
         FROM chat_messages m \
         LEFT JOIN chat_media c ON c.chat_id = m.chat_id AND c.message_id = m.message_id \
         WHERE m.chat_id = ? AND m.compacted_at IS NULL \
           AND (m.flags = 0 OR (m.flags = 4 AND c.message_id IS NOT NULL)) \
         ORDER BY m.id DESC LIMIT ?",
    )
    .bind(chat_id)
    .bind(config().memory.load_limit)
    .fetch_all(pool)
    .await
    .map_err(|error| format!("database: {error}"))?;
    if rows.is_empty() {
        return Ok(false);
    }
    let now = unix_now();
    let mut candidates = compact_candidates(rows, now);
    if candidates.is_empty() {
        return Ok(false);
    }
    candidates.reverse();
    let (text_candidates, junk_candidates): (Vec<_>, Vec<_>) =
        candidates.into_iter().partition(|row| row.6 == 0);
    let (log, selected) = compact_batch(text_candidates);
    if selected.is_empty() && junk_candidates.is_empty() {
        return Ok(false);
    }
    let summary_json = if selected.is_empty() {
        None
    } else {
        let previous_raw: Option<(String,)> =
            sqlx::query_as("SELECT summary FROM chat_summaries WHERE chat_id = ?")
                .bind(chat_id)
                .fetch_optional(pool)
                .await
                .map_err(|error| format!("database: {error}"))?;
        let previous = previous_raw
            .as_ref()
            .and_then(|(raw,)| snapcompact::parse_stored_archive(raw));
        let archive = snapcompact::build_snap_archive(previous.as_ref(), &log);
        Some(serde_json::to_string(&archive).map_err(|error| format!("serialize: {error}"))?)
    };
    let through = selected.iter().copied().max().unwrap_or(0);
    let mut marked = selected;
    let junk_ids = junk_batch(junk_candidates, marked.len(), log.chars().count());
    marked.extend(junk_ids);
    if marked.is_empty() {
        return Ok(false);
    }
    let mut tx = pool
        .begin()
        .await
        .map_err(|error| format!("database: {error}"))?;
    if let Some(summary) = summary_json.as_ref() {
        let _written: SqliteQueryResult = sqlx::query(
            "INSERT INTO chat_summaries (chat_id, summary, through_message_id, updated_at) VALUES (?, ?, ?, ?) ON CONFLICT(chat_id) DO UPDATE SET summary = excluded.summary, through_message_id = excluded.through_message_id, updated_at = excluded.updated_at",
        )
        .bind(chat_id)
        .bind(summary)
        .bind(through)
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(|error| format!("database: {error}"))?;
    }
    for chunk in marked.chunks(100) {
        let placeholders = iter::repeat_n("?", chunk.len())
            .collect::<Vec<_>>()
            .join(",");
        let query =
            format!("UPDATE chat_messages SET compacted_at = ? WHERE id IN ({placeholders})");
        // `placeholders` is built from the chunk length alone, never from a
        // message body, so the statement shape is fixed and injection-free;
        // sqlx 0.9 requires that audit to be stated explicitly.
        let mut request = sqlx::query(sqlx::AssertSqlSafe(query)).bind(now);
        for id in chunk {
            request = request.bind(id);
        }
        let _marked: SqliteQueryResult = request
            .execute(&mut *tx)
            .await
            .map_err(|error| format!("database: {error}"))?;
    }
    tx.commit()
        .await
        .map_err(|error| format!("database: {error}"))?;
    Ok(true)
}

/// One pass of ignore pruning, usage pruning and per-chat compaction.
async fn sweep_memory(cfg: &Settings) {
    match prune_expired_ignores(&cfg.database, unix_now()).await {
        Ok(_) => {}
        Err(error) => tracing::warn!(error = %error, "ignore cleanup failed"),
    }
    match prune(&cfg.database, unix_now()).await {
        Ok(_) => {}
        Err(error) => tracing::warn!("Usage cleanup failed: {error}"),
    }
    if cfg.chat.is_some() {
        compact_all_chats(cfg).await;
    }
}

/// Compacts every chat that still has replayable uncompacted messages.
pub(crate) async fn compact_all_chats(cfg: &Settings) {
    let chats: Vec<i64> = sqlx::query_scalar(
        "SELECT DISTINCT m.chat_id FROM chat_messages m \
         WHERE m.compacted_at IS NULL \
           AND (m.flags = 0 OR (m.flags = 4 AND EXISTS ( \
               SELECT 1 FROM chat_media c \
               WHERE c.chat_id = m.chat_id AND c.message_id = m.message_id)))",
    )
    .fetch_all(&cfg.database)
    .await
    .unwrap_or_default();
    for chat_id in chats {
        let lock = cfg.chat_lock(chat_id).await;
        let _guard = lock.write().await;
        for _ in 0..config().memory.compact_passes {
            match compact_chat(&cfg.database, chat_id).await {
                Ok(true) => {}
                Ok(false) => break,
                Err(reason) => {
                    tracing::warn!(
                        chat_id,
                        reason = %reason,
                        "memory compact failed"
                    );
                    break;
                }
            }
        }
    }
}

/// Periodically prunes expired ignores and compacted rows, then compacts chats.
pub(crate) async fn memory_compactor(cfg: Arc<Settings>) {
    for () in iter::repeat(()) {
        sweep_memory(&cfg).await;
        time::sleep(Duration::from_secs(config().memory.compact_interval_secs)).await;
    }
}
