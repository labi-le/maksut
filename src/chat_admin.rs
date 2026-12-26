//! Owner-facing inventory of chats and their stored memory.
//!
//! The web settings page must not read `chat_messages`, `group_settings`, or
//! `chat_settings` directly: the same rows back prompt assembly, so the
//! queries and the soft-delete live here.

use crate::*;
use sqlx::sqlite::SqliteQueryResult;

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
    /// Unix timestamp of historical compaction or a manual forget.
    pub compacted_at: Option<i64>,
    /// Media bound to this message, when it has any.
    pub media: Option<MediaView>,
}

/// One page of messages for one chat.
#[derive(Clone, Debug)]
pub(crate) struct ChatMemoryView {
    /// Newest messages first.
    pub messages: Vec<ChatMessageView>,
    /// Whether older messages exist before the last item in `messages`.
    pub has_more: bool,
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
    );
    let rows: Vec<Row> = sqlx::query_as(
        "WITH ids(chat_id) AS ( \
             SELECT chat_id FROM chats \
             UNION SELECT chat_id FROM chat_settings \
             UNION SELECT chat_id FROM group_settings \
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
                COALESCE(st.total, 0), COALESCE(st.active, 0) \
         FROM ids i \
         LEFT JOIN chats c ON c.chat_id = i.chat_id \
         LEFT JOIN group_settings g ON g.chat_id = i.chat_id \
         LEFT JOIN chat_settings s ON s.chat_id = i.chat_id \
         LEFT JOIN stats st ON st.chat_id = i.chat_id \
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
    let fetch_limit = page_limit.saturating_add(1);
    let mut rows = fetch_message_rows(pool, chat_id, before_id, fetch_limit).await?;
    let page_cap = usize::try_from(page_limit).unwrap_or(usize::MAX);
    let has_more = rows.len() > page_cap;
    if has_more {
        rows.truncate(page_cap);
    }
    Ok(ChatMemoryView {
        messages: rows.into_iter().map(map_message_row).collect(),
        has_more,
    })
}

/// What happened to a `forget` request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ForgetOutcome {
    /// The row was hidden from replay and search.
    Forgotten,
    /// The row already carried the forgotten bit; nothing changed.
    AlreadyForgotten,
    /// No row with that id exists in the chat.
    Missing,
}

/// Hides one message from replay and history search without deleting it.
///
/// The `FLAG_FORGOTTEN` bit is the marker retrieval filters check; the
/// transcript and any historical compaction timestamp stay in SQLite.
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
    let flags: Option<i64> =
        sqlx::query_scalar("SELECT flags FROM chat_messages WHERE chat_id = ? AND id = ?")
            .bind(chat_id)
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
    match flags {
        None => {
            drop(tx);
            return Ok(ForgetOutcome::Missing);
        }
        Some(flags) if flags & FLAG_FORGOTTEN != 0 => {
            drop(tx);
            return Ok(ForgetOutcome::AlreadyForgotten);
        }
        Some(_) => {}
    }
    let _updated: SqliteQueryResult = sqlx::query(
        "UPDATE chat_messages SET flags = flags | ?, compacted_at = COALESCE(compacted_at, ?) \
         WHERE chat_id = ? AND id = ?",
    )
    .bind(FLAG_FORGOTTEN)
    .bind(now)
    .bind(chat_id)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    if let Err(reason) = chat_selector_publish::mark_forgotten_tx(&mut tx, chat_id, id, now).await {
        tracing::warn!(%reason, "selector forget transaction failed");
        return Err(sqlx::Error::Protocol(reason));
    }
    tx.commit().await?;
    Ok(ForgetOutcome::Forgotten)
}
