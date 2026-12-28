//! Selection and revalidation of an old chat message used as the reply anchor.
//!
//! The model only ever names a SQLite `chat_messages.id` shown by `chat_search`
//! in the current turn. The Telegram message id is resolved from that row under
//! the current chat constraint immediately before delivery, so a row id can
//! never be mistaken for a Telegram id and a stale or foreign row cannot become
//! a reply target.

use crate::*;
use std::collections::HashSet;
use teloxide::types::{ChatKind, PublicChatKind};

/// Upper bound on result ids tracked from one turn's `chat_search` outputs.
const TRACKED_RESULTS_MAX: usize = 512;

/// `chat_messages.thread_id` marker for a topic message without a thread id.
const UNVERIFIABLE_THREAD_ID: i32 = -1;

/// Why a selected row cannot be used as the reply anchor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TargetError {
    /// The row is gone, in another chat, filtered, the current message, or has
    /// no Telegram id.
    Unavailable,
    /// The row belongs to another forum topic or its topic cannot be verified.
    WrongTopic,
}

impl TargetError {
    /// User-safe Russian reason returned to the model and logged.
    pub(crate) const fn message(self) -> &'static str {
        match self {
            Self::Unavailable => "оригинал недоступен в этом чате",
            Self::WrongTopic => "оригинал не привязан к текущей теме",
        }
    }
}

/// Forum topic id carried by one inbound Telegram message, for sending.
pub(crate) fn message_thread_id(message: &Message) -> Option<i32> {
    if message.is_topic_message {
        message.thread_id.map(|id| id.0.0)
    } else {
        None
    }
}

/// Topic scope stored in `chat_messages.thread_id`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TopicKey {
    /// Non-forum chat; stored as `NULL`.
    NonForum,
    /// Forum topic id, where `0` is General.
    Forum(i32),
    /// Topic message without a thread id; no row may match it.
    Unverifiable,
}

impl TopicKey {
    pub(crate) const fn stored(self) -> Option<i32> {
        match self {
            Self::NonForum => None,
            Self::Forum(id) => Some(id),
            Self::Unverifiable => Some(UNVERIFIABLE_THREAD_ID),
        }
    }

    fn from_stored(value: Option<i64>) -> Self {
        match value {
            None => Self::NonForum,
            Some(0) => Self::Forum(0),
            Some(id) if id > 0 => i32::try_from(id).map_or(Self::Unverifiable, Self::Forum),
            Some(_) => Self::Unverifiable,
        }
    }
}

/// Topic scope carried by one inbound Telegram message.
pub(crate) fn topic_key(message: &Message) -> TopicKey {
    if message.is_topic_message {
        return message
            .thread_id
            .map(|id| TopicKey::Forum(id.0.0))
            .unwrap_or(TopicKey::Unverifiable);
    }
    let ChatKind::Public(public) = &message.chat.kind else {
        return TopicKey::NonForum;
    };
    match &public.kind {
        PublicChatKind::Supergroup(group) if group.is_forum => TopicKey::Forum(0),
        PublicChatKind::Channel(_) | PublicChatKind::Group | PublicChatKind::Supergroup(_) => {
            TopicKey::NonForum
        }
    }
}

/// Telegram id of an actual same-chat reply parent, excluding topic roots.
pub(crate) fn confirmed_reply_parent(chat_id: ChatId, message: &Message) -> Option<i32> {
    let reply = message.reply_to_message()?;
    let parent_id = reply.id.0;
    if message.chat.id != chat_id
        || reply.chat.id != chat_id
        || message.id.0 <= 0_i32
        || parent_id <= 0_i32
        || parent_id == message.id.0
    {
        return None;
    }
    match topic_key(message) {
        TopicKey::Forum(topic) if topic > 0 && topic == parent_id => None,
        TopicKey::NonForum | TopicKey::Forum(_) | TopicKey::Unverifiable => Some(parent_id),
    }
}

/// Records every row id explicitly shown by one `chat_search` response.
///
/// Normal search emits `results`/`recent`; the expanded selector emits
/// `rows`/`context_rows`. Ids are strings in selector rows and integers
/// elsewhere, so both encodings are accepted.
pub(crate) fn track_shown_results(output: &str, ids: &mut HashSet<i64>) {
    let Ok(value) = serde_json::from_str::<Value>(output) else {
        return;
    };
    for section in ["results", "recent", "rows", "context_rows"] {
        let Some(rows) = value.get(section).and_then(Value::as_array) else {
            continue;
        };
        for row in rows {
            if let Some(id) = row.get("message_id").and_then(parse_id_value)
                && ids.len() < TRACKED_RESULTS_MAX
            {
                let _: bool = ids.insert(id);
            }
        }
    }
}

/// Parses the `message_id` argument of the selection tool as a positive row id.
///
/// # Errors
///
/// Returns a model-facing rejection when the argument is absent or not a
/// positive integer/numeric string.
pub(crate) fn parse_selection(args: &Value) -> Result<i64, String> {
    args.get("message_id")
        .and_then(parse_id_value)
        .ok_or_else(|| "укажи положительный message_id из результатов chat_search".to_owned())
}

/// Extracts one positive row id from a JSON number or numeric string.
fn parse_id_value(value: &Value) -> Option<i64> {
    let id = match value {
        Value::Number(number) => number.as_i64(),
        Value::String(text) => text.trim().parse::<i64>().ok(),
        Value::Null | Value::Bool(_) | Value::Array(_) | Value::Object(_) => None,
    }?;
    (id > 0).then_some(id)
}

/// Best-effort topic scope of the triggering message from its recorded row.
pub(crate) async fn current_topic(
    pool: &SqlitePool,
    chat_id: ChatId,
    current_message_id: i32,
) -> TopicKey {
    let topic: Option<Option<i64>> = sqlx::query_scalar(
        "SELECT thread_id FROM chat_messages \
         WHERE chat_id = ? AND message_id = ? AND role = 'user' \
         ORDER BY id DESC LIMIT 1",
    )
    .bind(chat_id.0)
    .bind(i64::from(current_message_id))
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    TopicKey::from_stored(topic.flatten())
}

/// Re-fetches the Telegram message id of a selected row under the current chat.
///
/// Rejects assistant/service rows, flagged or forgotten rows, known media,
/// attachment-only placeholders, rows without a Telegram id, the triggering
/// message itself, and rows from another chat or forum topic.
///
/// # Errors
///
/// Returns [`TargetError::Unavailable`] when the row is missing or ineligible,
/// or [`TargetError::WrongTopic`] when the forum topic cannot match.
pub(crate) async fn resolve(
    pool: &SqlitePool,
    chat_id: ChatId,
    current_message_id: i32,
    current_topic_key: TopicKey,
    row_id: i64,
) -> Result<MessageId, TargetError> {
    resolve_with_author(pool, chat_id, current_message_id, current_topic_key, row_id)
        .await
        .map(|(message_id, _)| message_id)
}

/// Same checks as [`resolve`], also returning the stored author id.
///
/// # Errors
///
/// Returns the same failures as [`resolve`].
pub(crate) async fn resolve_with_author(
    pool: &SqlitePool,
    chat_id: ChatId,
    current_message_id: i32,
    current_topic_key: TopicKey,
    row_id: i64,
) -> Result<(MessageId, i64), TargetError> {
    if current_topic_key == TopicKey::Unverifiable {
        return Err(TargetError::WrongTopic);
    }
    let row: Option<(i64, Option<i64>, i64)> = sqlx::query_as(
        "SELECT m.message_id, m.thread_id, m.author_id FROM chat_messages m \
         WHERE m.id = ? AND m.chat_id = ? AND m.role = 'user' AND m.author_id > 0 \
           AND m.flags = 0 AND trim(m.text) <> '' AND trim(m.text) <> '[вложение]' \
           AND NOT EXISTS ( \
             SELECT 1 FROM chat_media c \
             WHERE c.chat_id = m.chat_id AND c.message_id = m.message_id \
           ) \
           AND m.message_id IS NOT NULL AND m.message_id <> ? \
         LIMIT 1",
    )
    .bind(row_id)
    .bind(chat_id.0)
    .bind(i64::from(current_message_id))
    .fetch_optional(pool)
    .await
    .map_err(|_error| TargetError::Unavailable)?;
    let Some((raw_telegram_id, target_thread, author_id)) = row else {
        return Err(TargetError::Unavailable);
    };
    let target_topic = TopicKey::from_stored(target_thread);
    if target_topic != current_topic_key {
        return Err(TargetError::WrongTopic);
    }
    if raw_telegram_id <= 0 {
        return Err(TargetError::Unavailable);
    }
    let telegram_id = i32::try_from(raw_telegram_id).map_err(|_error| TargetError::Unavailable)?;
    Ok((MessageId(telegram_id), author_id))
}

/// Canonical row id of the human message referenced by a Telegram reply.
///
/// Returns `None` when the message is not a Telegram reply. A present reply is
/// verified under the current chat and topic and fails closed on a missing,
/// duplicate, ignored, bot, self, or otherwise ineligible target row.
pub(crate) async fn native_reply_target(
    pool: &SqlitePool,
    message: &Message,
    sender_id: UserId,
    reply_ignored: bool,
) -> Option<Result<i64, TargetError>> {
    let reply = message.reply_to_message()?;
    Some(resolve_native_target(pool, message, reply, sender_id, reply_ignored).await)
}

/// Validates the Telegram reply and its unique canonical participant row.
///
/// # Errors
///
/// Returns the rejection reason when the reply is ineligible or its row fails
/// revalidation.
async fn resolve_native_target(
    pool: &SqlitePool,
    message: &Message,
    reply: &Message,
    sender_id: UserId,
    reply_ignored: bool,
) -> Result<i64, TargetError> {
    if reply_ignored || reply.chat.id != message.chat.id {
        return Err(TargetError::Unavailable);
    }
    let current_topic = topic_key(message);
    if current_topic == TopicKey::Unverifiable
        || ((reply.is_topic_message || reply.thread_id.is_some())
            && topic_key(reply) != current_topic)
    {
        return Err(TargetError::WrongTopic);
    }
    let author = reply
        .from
        .as_ref()
        .filter(|user| !user.is_bot && user.id != sender_id && user.id.0 != 0)
        .ok_or(TargetError::Unavailable)?;
    let author_id = i64::try_from(author.id.0).map_err(|_error| TargetError::Unavailable)?;
    let rows: Vec<i64> = sqlx::query_scalar(
        "SELECT id FROM chat_messages \
         WHERE chat_id = ? AND message_id = ? AND author_id = ? \
         ORDER BY id LIMIT 2",
    )
    .bind(message.chat.id.0)
    .bind(i64::from(reply.id.0))
    .bind(author_id)
    .fetch_all(pool)
    .await
    .map_err(|_error| TargetError::Unavailable)?;
    if rows.len() != 1 {
        return Err(TargetError::Unavailable);
    }
    let Some(row_id) = rows.first().copied() else {
        return Err(TargetError::Unavailable);
    };
    let _telegram_id = resolve(pool, message.chat.id, message.id.0, current_topic, row_id).await?;
    Ok(row_id)
}
