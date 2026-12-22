//! Owner-facing inventory of chats and their stored memory.
//!
//! The web settings page must not read `chat_messages`, `chat_summaries`,
//! `group_settings`, or `chat_settings` directly: the same rows back prompt
//! assembly, so the queries and the soft-delete live here and reuse the memory
//! module's validation.

use crate::*;

/// Upper bound on one chat listing.
pub(crate) const CHAT_LIMIT: i64 = 200;
/// Upper bound on the messages returned in one page for a chat.
pub(crate) const MESSAGE_LIMIT: i64 = 100;

/// One known chat with its router settings and memory counters.
#[derive(Clone, Debug)]
pub(crate) struct ChatOverview {
    /// Telegram chat identifier.
    pub chat_id: i64,
    /// Last seen title; empty for a chat first seen before the `chats` table.
    pub title: String,
    /// `private`, `group`, `supergroup`, or `channel`; empty when unknown.
    pub kind: String,
    /// Effective group toggle; `None` for a private chat.
    pub enabled: Option<bool>,
    /// Effective router settings.
    pub router: ChatRouterSettings,
    /// Stored messages, compacted ones included.
    pub messages_total: i64,
    /// Messages still replayed into the prompt.
    pub messages_active: i64,
    /// When the chat summary was last written.
    pub summary_updated_at: Option<i64>,
    /// Characters in the stored summary.
    pub summary_chars: i64,
}

/// One stored summary rendered for the web settings page.
#[derive(Clone, Debug)]
pub(crate) struct SummaryView {
    /// Plain text reconstructed from the snapcompact archive or legacy text.
    pub text: String,
    /// Unix timestamp of the last write.
    pub updated_at: i64,
    /// Characters in the stored value.
    pub chars: i64,
}

/// Stored media attached to one message.
#[derive(Clone, Debug)]
pub(crate) struct MediaView {
    /// `chat_media.kind`.
    pub kind: String,
    /// MIME type stored with the blob; empty when unknown.
    pub mime: String,
    /// Description stored with the blob; empty when the blob row is missing.
    pub description: String,
    /// Blob size in bytes.
    pub bytes: i64,
    /// Whether the bytes can still be served from the object store.
    pub available: bool,
}

/// One stored message as the owner sees it.
#[derive(Clone, Debug)]
pub(crate) struct ChatMessageView {
    /// `chat_messages.id`, the key `forget` accepts.
    pub id: i64,
    /// Telegram id of the author, `0` for assistant turns.
    pub author_id: i64,
    /// Display name of the author.
    pub author_name: String,
    /// `user` or `assistant`.
    pub role: String,
    /// Stored body.
    pub text: String,
    /// Bitmask of `FLAG_*` values.
    pub flags: i64,
    /// Unix timestamp of the message.
    pub created_at: i64,
    /// Unix timestamp of compaction or a manual forget.
    pub compacted_at: Option<i64>,
    /// Media bound to this message, when it has any.
    pub media: Option<MediaView>,
}

/// The summary (on the first page) and one page of messages for one chat.
#[derive(Clone, Debug)]
pub(crate) struct ChatMemoryView {
    /// Stored summary, when the chat has one.
    pub summary: Option<SummaryView>,
    /// Newest messages first.
    pub messages: Vec<ChatMessageView>,
    /// Whether older messages exist before the last item in `messages`.
    pub has_more: bool,
}

/// Why a summary replacement did not land.
#[derive(Debug)]
pub(crate) enum SummaryWriteError {
    /// The text failed `validate_summary`; maps to 400.
    Rejected(String),
    /// The row could not be written; maps to 500.
    Storage(&'static str),
}

impl SummaryWriteError {
    /// Returns the message to show the caller.
    pub(crate) fn message(&self) -> &str {
        match self {
            Self::Rejected(message) => message,
            Self::Storage(message) => message,
        }
    }

    /// Reports whether this failure is internal rather than a rejection.
    pub(crate) const fn is_internal(&self) -> bool {
        matches!(self, Self::Storage(_))
    }
}

/// Lists every chat known to any memory or settings table.
///
/// # Errors
///
/// Returns the SQLite error when the query fails.
pub(crate) async fn list_chat_overviews(
    pool: &SqlitePool,
) -> Result<Vec<ChatOverview>, sqlx::Error> {
    type Row = (
        i64,
        String,
        String,
        Option<i64>,
        Option<String>,
        Option<f64>,
        i64,
        i64,
        Option<i64>,
        i64,
    );
    let rows: Vec<Row> = sqlx::query_as(
        "WITH ids(chat_id) AS ( \
             SELECT chat_id FROM chats \
             UNION SELECT chat_id FROM chat_settings \
             UNION SELECT chat_id FROM group_settings \
             UNION SELECT chat_id FROM chat_summaries \
             UNION SELECT chat_id FROM chat_messages \
         ), stats AS ( \
             SELECT m.chat_id, COUNT(*) AS total, \
                    SUM(CASE WHEN m.compacted_at IS NULL \
                                  AND (m.flags = 0 OR (m.flags = 4 AND c.message_id IS NOT NULL)) \
                             THEN 1 ELSE 0 END) AS active \
             FROM chat_messages m \
             LEFT JOIN chat_media c ON c.chat_id = m.chat_id AND c.message_id = m.message_id \
             GROUP BY m.chat_id \
         ) \
         SELECT i.chat_id, COALESCE(c.title, ''), COALESCE(c.kind, ''), g.enabled, \
                s.router_mode, s.router_min_confidence, \
                COALESCE(st.total, 0), COALESCE(st.active, 0), \
                su.updated_at, COALESCE(LENGTH(su.summary), 0) \
         FROM ids i \
         LEFT JOIN chats c ON c.chat_id = i.chat_id \
         LEFT JOIN group_settings g ON g.chat_id = i.chat_id \
         LEFT JOIN chat_settings s ON s.chat_id = i.chat_id \
         LEFT JOIN stats st ON st.chat_id = i.chat_id \
         LEFT JOIN chat_summaries su ON su.chat_id = i.chat_id \
         ORDER BY i.chat_id LIMIT ?",
    )
    .bind(CHAT_LIMIT)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(
            |(
                chat_id,
                title,
                kind,
                enabled,
                router_mode,
                router_min_confidence,
                messages_total,
                messages_active,
                summary_updated_at,
                summary_chars,
            )| {
                let group = matches!(kind.as_str(), "group" | "supergroup")
                    || (kind.is_empty() && chat_id < 0);
                let stored = router_mode.zip(router_min_confidence);
                ChatOverview {
                    chat_id,
                    title,
                    kind,
                    enabled: group.then(|| enabled == Some(1)),
                    router: ChatRouterSettings::compose(ChatId(chat_id), stored),
                    messages_total,
                    messages_active,
                    summary_updated_at,
                    summary_chars,
                }
            },
        )
        .collect())
}

/// Raw SQLite row projected into [`ChatMessageView`].
type MessageRow = (
    i64,
    i64,
    String,
    String,
    String,
    i64,
    i64,
    Option<i64>,
    Option<String>,
    String,
    String,
    i64,
    i64,
);

/// Fetches up to `fetch_limit` raw message rows for one chat, newest first.
///
/// # Errors
///
/// Returns the SQLite error when the query fails.
async fn fetch_message_rows(
    pool: &SqlitePool,
    chat_id: i64,
    before_id: Option<i64>,
    fetch_limit: i64,
) -> Result<Vec<MessageRow>, sqlx::Error> {
    if let Some(cursor) = before_id {
        sqlx::query_as(
            "SELECT m.id, m.author_id, m.author_name, m.role, m.text, m.flags, \
                    m.created_at, m.compacted_at, c.kind, COALESCE(b.mime, ''), \
                    COALESCE(b.description, ''), COALESCE(b.bytes, 0), \
                    CASE WHEN c.storage_key <> '' AND b.sha256 IS NOT NULL THEN 1 ELSE 0 END \
             FROM chat_messages m \
             LEFT JOIN chat_media c ON c.chat_id = m.chat_id AND c.message_id = m.message_id \
             LEFT JOIN chat_media_blobs b ON b.sha256 = c.storage_key \
             WHERE m.chat_id = ? AND m.id < ? ORDER BY m.id DESC LIMIT ?",
        )
        .bind(chat_id)
        .bind(cursor)
        .bind(fetch_limit)
        .fetch_all(pool)
        .await
    } else {
        sqlx::query_as(
            "SELECT m.id, m.author_id, m.author_name, m.role, m.text, m.flags, \
                    m.created_at, m.compacted_at, c.kind, COALESCE(b.mime, ''), \
                    COALESCE(b.description, ''), COALESCE(b.bytes, 0), \
                    CASE WHEN c.storage_key <> '' AND b.sha256 IS NOT NULL THEN 1 ELSE 0 END \
             FROM chat_messages m \
             LEFT JOIN chat_media c ON c.chat_id = m.chat_id AND c.message_id = m.message_id \
             LEFT JOIN chat_media_blobs b ON b.sha256 = c.storage_key \
             WHERE m.chat_id = ? ORDER BY m.id DESC LIMIT ?",
        )
        .bind(chat_id)
        .bind(fetch_limit)
        .fetch_all(pool)
        .await
    }
}

/// Maps one raw SQLite message row into [`ChatMessageView`].
fn map_message_row(
    (
        id,
        author_id,
        author_name,
        role,
        text,
        flags,
        created_at,
        compacted_at,
        media_kind,
        media_mime,
        media_description,
        media_bytes,
        media_available,
    ): MessageRow,
) -> ChatMessageView {
    ChatMessageView {
        id,
        author_id,
        author_name,
        role,
        text,
        flags,
        created_at,
        compacted_at,
        media: media_kind.map(|kind| MediaView {
            kind,
            mime: media_mime,
            description: media_description,
            bytes: media_bytes,
            available: media_available != 0,
        }),
    }
}

/// Loads one page of messages for a chat, newest first.
///
/// When `before_id` is `Some`, returns only messages with `id < before_id` and
/// skips reading `chat_summaries` so scrollback does not re-transfer a large
/// summary on every page.
///
/// # Errors
///
/// Returns the SQLite error when a query fails.
pub(crate) async fn chat_memory_page(
    pool: &SqlitePool,
    chat_id: i64,
    before_id: Option<i64>,
    limit: i64,
) -> Result<ChatMemoryView, sqlx::Error> {
    let page_limit = limit.clamp(1, MESSAGE_LIMIT);
    let summary: Option<(String, i64, i64)> = if before_id.is_none() {
        sqlx::query_as(
            "SELECT summary, updated_at, LENGTH(summary) FROM chat_summaries WHERE chat_id = ?",
        )
        .bind(chat_id)
        .fetch_optional(pool)
        .await?
    } else {
        None
    };
    let fetch_limit = page_limit.saturating_add(1);
    let mut rows = fetch_message_rows(pool, chat_id, before_id, fetch_limit).await?;
    let page_cap = usize::try_from(page_limit).unwrap_or(usize::MAX);
    let has_more = rows.len() > page_cap;
    if has_more {
        rows.truncate(page_cap);
    }
    Ok(ChatMemoryView {
        summary: summary.map(|(raw, updated_at, chars)| SummaryView {
            text: summary_text(&raw),
            updated_at,
            chars,
        }),
        messages: rows.into_iter().map(map_message_row).collect(),
        has_more,
    })
}

/// Renders a stored summary value as plain text.
fn summary_text(raw: &str) -> String {
    snapcompact::parse_stored_archive(raw).map_or_else(String::new, |archive| {
        snapcompact::to_plain_text(&archive.text)
    })
}

/// Replaces the chat summary with validated plain text.
///
/// The stored value is legacy plain text on purpose: `parse_stored_archive`
/// already understands it, so the next compaction folds the new summary into a
/// fresh archive without a second encoding.
///
/// # Errors
///
/// Returns [`SummaryWriteError::Rejected`] when `validate_summary` refuses the
/// text and [`SummaryWriteError::Storage`] when the row cannot be written.
pub(crate) async fn replace_chat_summary(
    pool: &SqlitePool,
    chat_id: i64,
    raw: &str,
) -> Result<String, SummaryWriteError> {
    let text = validate_summary(raw).map_err(SummaryWriteError::Rejected)?;
    let written = sqlx::query(
        "INSERT INTO chat_summaries (chat_id, summary, through_message_id, updated_at) \
         VALUES (?, ?, COALESCE((SELECT through_message_id FROM chat_summaries WHERE chat_id = ?), 0), ?) \
         ON CONFLICT(chat_id) DO UPDATE SET summary = excluded.summary, updated_at = excluded.updated_at",
    )
    .bind(chat_id)
    .bind(&text)
    .bind(chat_id)
    .bind(unix_now())
    .execute(pool)
    .await;
    match written {
        Ok(_) => Ok(text),
        Err(error) => {
            tracing::warn!(%error, "chat summary write failed");
            Err(SummaryWriteError::Storage("не удалось записать сводку"))
        }
    }
}

/// Deletes the chat summary; returns whether a row existed.
///
/// # Errors
///
/// Returns the SQLite error when the delete fails.
pub(crate) async fn delete_chat_summary(
    pool: &SqlitePool,
    chat_id: i64,
) -> Result<bool, sqlx::Error> {
    let rows = sqlx::query("DELETE FROM chat_summaries WHERE chat_id = ?")
        .bind(chat_id)
        .execute(pool)
        .await?;
    Ok(rows.rows_affected() > 0)
}

/// What happened to a `forget` request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ForgetOutcome {
    /// The row was hidden from replay and search.
    Forgotten,
    /// The row already carried the forgotten bit; nothing changed.
    AlreadyForgotten,
    /// The row is inside the chat summary, so its text is injected every turn;
    /// the owner must edit the summary instead.
    InSummary,
    /// No row with that id exists in the chat.
    Missing,
}

/// Hides one message from replay and history search without deleting it.
///
/// `compacted_at` alone cannot mark a manual forget: ordinary compaction sets
/// it too. The `FLAG_FORGOTTEN` bit is the marker every retrieval filter checks,
/// while the transcript and authorship stay in SQLite.
///
/// # Errors
///
/// Returns the SQLite error when the lookup or update fails.
pub(crate) async fn forget_chat_message(
    pool: &SqlitePool,
    chat_id: i64,
    id: i64,
) -> Result<ForgetOutcome, sqlx::Error> {
    let now = unix_now();
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    // One conditional update decides the outcome: a message the compactor
    // folded into the summary between a read and the write stays untouched
    // instead of gaining the forgotten bit inside the summary.
    let updated = sqlx::query(
        "UPDATE chat_messages SET flags = flags | ?, compacted_at = ? \
         WHERE chat_id = ? AND id = ? AND compacted_at IS NULL AND (flags & ?) = 0",
    )
    .bind(FLAG_FORGOTTEN)
    .bind(now)
    .bind(chat_id)
    .bind(id)
    .bind(FLAG_FORGOTTEN)
    .execute(&mut *tx)
    .await?;
    if updated.rows_affected() > 0 {
        if let Err(reason) =
            chat_selector_publish::mark_forgotten_tx(&mut tx, chat_id, id, now).await
        {
            tracing::warn!(%reason, "selector forget transaction failed");
            return Err(sqlx::Error::Protocol(reason));
        }
        tx.commit().await?;
        return Ok(ForgetOutcome::Forgotten);
    }
    let row: Option<(i64, Option<i64>)> = sqlx::query_as(
        "SELECT flags, compacted_at FROM chat_messages WHERE chat_id = ? AND id = ?",
    )
    .bind(chat_id)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    drop(tx);
    Ok(match row {
        None => ForgetOutcome::Missing,
        Some((flags, _)) if flags & FLAG_FORGOTTEN != 0 => ForgetOutcome::AlreadyForgotten,
        Some(_) => ForgetOutcome::InSummary,
    })
}
