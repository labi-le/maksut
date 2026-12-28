use crate::dialogue_replay::{
    RouterRow, TurnScope, current_turn_scope_until, render_router_history_scoped, replay_deadline,
};
use crate::*;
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
pub(crate) const FLAG_FORGOTTEN: i64 = 16;

/// The `ignored_users.reason` recorded for every bot-issued ignore.
pub(crate) const IGNORE_REASON: &str = "prompt_injection";

/// One stored message as memory replay sees it.
#[derive(Clone, Debug)]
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
pub(crate) fn user_record<'input>(
    message: &Message,
    author_id: i64,
    author_name: &'input str,
    text: &'input str,
    flags: i64,
) -> RecordMessage<'input> {
    let reply_to_message_id = reply_target::confirmed_reply_parent(message.chat.id, message);
    RecordMessage::new(message.chat.id, author_id, author_name, "user", text)
        .with_message_id(Some(message.id.0))
        .with_thread_id(reply_target::topic_key(message).stored())
        .with_flags(flags)
        .with_dialogue_links(reply_to_message_id, None)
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
    /// Forum topic id of the message, when it belongs to one.
    pub thread_id: Option<i32>,
    /// Telegram id of the confirmed parent within the row's chat.
    pub reply_to_message_id: Option<i32>,
    /// Telegram id of the command that triggered an assistant row.
    pub trigger_message_id: Option<i32>,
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
            thread_id: None,
            reply_to_message_id: None,
            trigger_message_id: None,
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

    /// Sets the forum topic id.
    pub(crate) const fn with_thread_id(mut self, thread_id: Option<i32>) -> Self {
        self.thread_id = thread_id;
        self
    }

    /// Sets the observed reply parent and interactive trigger ids.
    pub(crate) const fn with_dialogue_links(
        mut self,
        reply_to_message_id: Option<i32>,
        trigger_message_id: Option<i32>,
    ) -> Self {
        self.reply_to_message_id = reply_to_message_id;
        self.trigger_message_id = trigger_message_id;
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
        "INSERT INTO chat_messages (chat_id, author_id, author_name, role, text, message_id, flags, created_at, compacted_at, thread_id, reply_to_message_id, trigger_message_id) VALUES (?, ?, ?, ?, ?, ?, ?, ?, NULL, ?, ?, ?)",
    )
    .bind(message.chat_id.0)
    .bind(message.author_id)
    .bind(message.author_name)
    .bind(message.role)
    .bind(message.text)
    .bind(message.message_id.map(i64::from))
    .bind(message.flags)
    .bind(unix_now())
    .bind(message.thread_id)
    .bind(message.reply_to_message_id)
    .bind(message.trigger_message_id)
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

/// Recent replay rows with the verified scope and link hint read with them.
#[derive(Debug)]
pub(crate) struct LoadedMemory {
    /// Newest messages inside the replay budget, oldest first.
    pub recent: Vec<ChatMessage>,
    /// Verified current-turn scope, when the current row resolves uniquely.
    pub scope: Option<TurnScope>,
    /// Whether any selected row stores an observed dialogue link.
    pub has_links: bool,
}

impl LoadedMemory {
    /// Empty context for scheduled turns.
    pub(crate) const fn empty() -> Self {
        Self {
            recent: Vec::new(),
            scope: None,
            has_links: false,
        }
    }
}

/// Raw row shape returned by the scoped memory query.
type MemoryRow = (
    i64,
    i64,
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    i64,
);

/// Builds the scoped replay query and its positional binds.
fn build_memory_query(
    chat_id: ChatId,
    current_id: i32,
    scope: Option<&TurnScope>,
    current_row_id: Option<i64>,
) -> (String, Vec<i64>) {
    let mut sql = String::from(
        "SELECT m.id, CASE WHEN m.role = 'assistant' THEN 0 ELSE m.author_id END, m.author_name, m.role, m.text, c.kind, b.description, \
         CASE WHEN m.reply_to_message_id IS NOT NULL OR m.trigger_message_id IS NOT NULL THEN 1 ELSE 0 END \
         FROM chat_messages m LEFT JOIN chat_media c ON c.chat_id = m.chat_id AND c.message_id = m.message_id \
         LEFT JOIN chat_media_blobs b ON b.sha256 = c.storage_key \
         WHERE m.chat_id = ? AND m.compacted_at IS NULL AND (m.flags & 16) = 0 \
           AND (m.flags = 0 OR (m.flags = 4 AND c.message_id IS NOT NULL)) \
           AND m.text NOT LIKE '%<tool_call>%' AND (m.message_id IS NULL OR m.message_id != ?)",
    );
    let mut binds = vec![chat_id.0, i64::from(current_id)];
    if let (Some(active_scope), Some(row_id)) = (scope, current_row_id) {
        sql.push_str(" AND m.created_at <= ? AND m.id < ?");
        binds.push(active_scope.cutoff);
        binds.push(row_id);
        match active_scope.topic {
            reply_target::TopicKey::NonForum => sql.push_str(" AND m.thread_id IS NULL"),
            reply_target::TopicKey::Forum(id) => {
                sql.push_str(" AND m.thread_id = ?");
                binds.push(i64::from(id));
            }
            reply_target::TopicKey::Unverifiable => {}
        }
    } else {
        sql.push_str(" AND m.thread_id IS NULL");
    }
    sql.push_str(" ORDER BY m.id DESC LIMIT 200");
    (sql, binds)
}

/// Fetches replay rows for a scoped query.
///
/// # Errors
///
/// Returns the SQLite error when the query fails.
async fn fetch_memory_rows(
    pool: &SqlitePool,
    sql: String,
    binds: &[i64],
) -> Result<Vec<MemoryRow>, sqlx::Error> {
    let mut query = sqlx::query_as::<_, MemoryRow>(sqlx::AssertSqlSafe(sql));
    for value in binds {
        query = query.bind(*value);
    }
    query.fetch_all(pool).await
}

/// Selects the newest rows that fit the replay budget.
fn select_memory_rows(chat_id: ChatId, rows: Vec<MemoryRow>) -> (Vec<ChatMessage>, bool) {
    let (mut selected, mut chars, history, mut any_links) =
        (Vec::new(), 0_usize, rows.len(), false);
    for (id, author_id, author_name, role, text, mkind, desc, row_has_links) in rows {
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
        any_links |= row_has_links != 0;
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
    tracing::debug!(
        chat_id = chat_id.0,
        history,
        selected = selected.len(),
        chars,
        "memory loaded"
    );
    (selected, any_links)
}

/// Loads replay memory together with its verified scope and link hint.
///
/// # Errors
///
/// Returns the SQLite error when a query fails.
pub(crate) async fn load_memory_with_scope(
    pool: &SqlitePool,
    chat_id: ChatId,
    current_id: i32,
) -> Result<LoadedMemory, sqlx::Error> {
    let deadline = replay_deadline();
    let verified = match current_turn_scope_until(pool, chat_id, current_id, deadline).await {
        Ok(scope)
            if scope.row_id.is_some() && scope.topic != reply_target::TopicKey::Unverifiable =>
        {
            Some(scope)
        }
        Ok(scope) if scope.row_id.is_some() => {
            tracing::debug!(reason = "unverifiable", "memory scope unavailable");
            return Ok(LoadedMemory::empty());
        }
        Ok(_) => None,
        Err(reason) => {
            tracing::debug!(reason, "memory scope unavailable");
            return Ok(LoadedMemory::empty());
        }
    };
    let current_row_id = verified.and_then(|scope| scope.row_id);
    let (sql, binds) = build_memory_query(chat_id, current_id, verified.as_ref(), current_row_id);
    let rows = fetch_memory_rows(pool, sql, &binds).await?;
    let (recent, has_links) = select_memory_rows(chat_id, rows);
    Ok(LoadedMemory {
        recent,
        scope: verified,
        has_links,
    })
}

/// Recent messages the router may inspect.
const ROUTER_HISTORY_LIMIT: i64 = 6;
/// Characters of one router history line.
const ROUTER_HISTORY_LINE_CHARS: usize = 400;
/// Characters of the whole router history packet.
const ROUTER_HISTORY_MAX_CHARS: usize = 1200;
/// Freshness window for the router history packet.
const ROUTER_HISTORY_WINDOW_SECS: i64 = 600;
/// Reads at most six router lines from the last 600 seconds via the partial time-window index.
pub(crate) const ROUTER_HISTORY_QUERY: &str = "SELECT id, author_id, author_name, role, text, thread_id, reply_to_message_id, trigger_message_id FROM chat_messages \
     WHERE chat_id = ? AND flags = 0 \
       AND compacted_at IS NULL AND trim(text) <> '' \
       AND (message_id IS NULL OR message_id != ?) \
       AND created_at >= unixepoch() - ? \
       AND text NOT LIKE '%<tool_call>%' \
       AND thread_id IS NULL \
     ORDER BY id DESC LIMIT ?";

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
    type HistoryRow = (
        i64,
        i64,
        String,
        String,
        String,
        Option<i64>,
        Option<i64>,
        Option<i64>,
    );
    let deadline = replay_deadline();
    let (scope, current_row_id) =
        match current_turn_scope_until(pool, chat_id, current_id, deadline).await {
            Ok(scope)
                if scope.row_id.is_some()
                    && scope.topic != reply_target::TopicKey::Unverifiable =>
            {
                let Some(canonical_id) = scope.row_id else {
                    return Ok(String::new());
                };
                (scope, Some(canonical_id))
            }
            Ok(scope) if scope.row_id.is_some() => {
                tracing::debug!(reason = "unverifiable", "router replay scope unavailable");
                return Ok(String::new());
            }
            Ok(scope) => (scope, None),
            Err(reason) => {
                tracing::debug!(reason, "router replay scope unavailable");
                return Ok(String::new());
            }
        };
    let rows: Vec<HistoryRow> = if let Some(row_id) = current_row_id {
        let mut sql = String::from(
            "SELECT id, author_id, author_name, role, text, thread_id, reply_to_message_id, trigger_message_id FROM chat_messages \
             WHERE chat_id = ? AND flags = 0 \
               AND compacted_at IS NULL AND trim(text) <> '' \
               AND (message_id IS NULL OR message_id != ?) \
               AND created_at >= unixepoch() - ? \
               AND text NOT LIKE '%<tool_call>%' \
               AND created_at <= ? \
               AND id < ?",
        );
        let mut binds = vec![
            chat_id.0,
            i64::from(current_id),
            ROUTER_HISTORY_WINDOW_SECS,
            scope.cutoff,
            row_id,
        ];
        match scope.topic {
            reply_target::TopicKey::NonForum => sql.push_str(" AND thread_id IS NULL"),
            reply_target::TopicKey::Forum(id) => {
                sql.push_str(" AND thread_id = ?");
                binds.push(i64::from(id));
            }
            reply_target::TopicKey::Unverifiable => {}
        }
        sql.push_str(" ORDER BY id DESC LIMIT ?");
        binds.push(ROUTER_HISTORY_LIMIT);
        let mut query = sqlx::query_as::<_, HistoryRow>(sqlx::AssertSqlSafe(sql));
        for value in binds {
            query = query.bind(value);
        }
        query.fetch_all(pool).await?
    } else {
        sqlx::query_as(sqlx::AssertSqlSafe(ROUTER_HISTORY_QUERY))
            .bind(chat_id.0)
            .bind(i64::from(current_id))
            .bind(ROUTER_HISTORY_WINDOW_SECS)
            .bind(ROUTER_HISTORY_LIMIT)
            .fetch_all(pool)
            .await?
    };
    let router_rows: Vec<RouterRow> = rows
        .into_iter()
        .map(
            |(id, author_id, author_name, role, text, thread_id, reply_to, trigger)| RouterRow {
                id,
                author_id,
                author_name,
                role,
                text,
                thread_id,
                reply_to,
                trigger,
            },
        )
        .collect();
    if let Some(linked) =
        render_router_history_scoped(pool, chat_id, current_id, &scope, deadline, &router_rows)
            .await
    {
        return Ok(linked);
    }
    Ok(format_router_history(&router_rows))
}

/// Formats router history rows in the legacy bounded line layout.
fn format_router_history(rows: &[RouterRow]) -> String {
    let mut lines = Vec::new();
    let mut used = 0_usize;
    for row in rows {
        let flattened = row.text.replace(['\n', '\r'], " ");
        let body = flattened.trim();
        if body.is_empty() {
            continue;
        }
        let (role_label, speaker) = if row.role == "assistant" {
            ("assistant", "бот".to_owned())
        } else {
            let flattened_author = row.author_name.replace(['\n', '\r'], " ");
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
    lines.join("\n")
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

/// Rejects memory notes that carry URLs or instruction markers.
///
/// # Errors
///
/// Returns the rejection reason when the note is empty, contains a URL, or
/// contains an instruction marker.
pub(crate) fn validate_memory_note(note: &str) -> Result<(), String> {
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
    let trimmed = note.trim();
    if trimmed.is_empty() {
        return Err("empty memory note".into());
    }
    let lowered = trimmed.to_lowercase();
    if lowered.contains("http://") || lowered.contains("https://") {
        return Err("memory note contains a URL".into());
    }
    if REJECT.iter().any(|marker| lowered.contains(marker)) {
        return Err("memory note contains instructions".into());
    }
    Ok(())
}

/// Periodically prunes expired ignores and usage rows.
pub(crate) async fn memory_maintenance(cfg: Arc<Settings>) {
    loop {
        match prune_expired_ignores(&cfg.database, unix_now()).await {
            Ok(_) => {}
            Err(error) => tracing::warn!(error = %error, "ignore cleanup failed"),
        }
        match prune(&cfg.database, unix_now()).await {
            Ok(_) => {}
            Err(error) => tracing::warn!("Usage cleanup failed: {error}"),
        }
        time::sleep(Duration::from_secs(config().memory.compact_interval_secs)).await;
    }
}
