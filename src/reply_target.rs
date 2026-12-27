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

/// Topic key stored in `chat_messages.thread_id`.
///
/// A topic message keeps its thread id, a forum General message stores `0`,
/// and a non-forum message stores `NULL`, so an unverifiable forum topic row
/// never matches a current topic.
pub(crate) fn topic_key(message: &Message) -> Option<i32> {
    if message.is_topic_message {
        return message.thread_id.map(|id| id.0.0).or(Some(0));
    }
    let ChatKind::Public(public) = &message.chat.kind else {
        return None;
    };
    match &public.kind {
        PublicChatKind::Supergroup(group) if group.is_forum => Some(0),
        PublicChatKind::Channel(_) | PublicChatKind::Group | PublicChatKind::Supergroup(_) => None,
    }
}

/// Records every row id explicitly shown by one `chat_search` response.
///
/// Normal search emits `results`/`recent`; the expanded selector emits
/// `rows`/`context_rows`/`media_results`. Ids are strings in selector rows and
/// integers elsewhere, so both encodings are accepted.
pub(crate) fn track_shown_results(output: &str, ids: &mut HashSet<i64>) {
    let Ok(value) = serde_json::from_str::<Value>(output) else {
        return;
    };
    for section in ["results", "recent", "rows", "context_rows", "media_results"] {
        let Some(rows) = value.get(section).and_then(Value::as_array) else {
            continue;
        };
        for row in rows {
            for field in ["message_id", "for_message_id"] {
                if let Some(id) = row.get(field).and_then(parse_id_value)
                    && ids.len() < TRACKED_RESULTS_MAX
                {
                    let _: bool = ids.insert(id);
                }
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

/// Best-effort topic key of the triggering message from its recorded row.
pub(crate) async fn current_topic(
    pool: &SqlitePool,
    chat_id: ChatId,
    current_message_id: i32,
) -> Option<i32> {
    let topic: Option<Option<i64>> = sqlx::query_scalar(
        "SELECT thread_id FROM chat_messages \
         WHERE chat_id = ? AND message_id = ? AND role = 'user' \
         ORDER BY id DESC LIMIT 1",
    )
    .bind(chat_id.0)
    .bind(i64::from(current_message_id))
    .fetch_optional(pool)
    .await
    .ok()?;
    topic.flatten().and_then(|value| i32::try_from(value).ok())
}

/// Re-fetches the Telegram message id of a selected row under the current chat.
///
/// Rejects assistant/service rows, flagged or forgotten rows, rows without a
/// Telegram id, the triggering message itself, and rows from another chat or
/// forum topic. A missing target topic when the trigger is in a topic is not
/// verifiable and therefore rejected.
///
/// # Errors
///
/// Returns [`TargetError::Unavailable`] when the row is missing or ineligible,
/// or [`TargetError::WrongTopic`] when the forum topic cannot match.
pub(crate) async fn resolve(
    pool: &SqlitePool,
    chat_id: ChatId,
    current_message_id: i32,
    current_topic_key: Option<i32>,
    row_id: i64,
) -> Result<MessageId, TargetError> {
    let row: Option<(i64, Option<i64>)> = sqlx::query_as(
        "SELECT message_id, thread_id FROM chat_messages \
         WHERE id = ? AND chat_id = ? AND role = 'user' AND author_id > 0 \
           AND flags = 0 AND trim(text) <> '' \
           AND message_id IS NOT NULL AND message_id <> ? \
         LIMIT 1",
    )
    .bind(row_id)
    .bind(chat_id.0)
    .bind(i64::from(current_message_id))
    .fetch_optional(pool)
    .await
    .map_err(|_error| TargetError::Unavailable)?;
    let Some((raw_telegram_id, target_thread)) = row else {
        return Err(TargetError::Unavailable);
    };
    if target_thread != current_topic_key.map(i64::from) {
        return Err(TargetError::WrongTopic);
    }
    if raw_telegram_id <= 0 {
        return Err(TargetError::Unavailable);
    }
    let telegram_id = i32::try_from(raw_telegram_id).map_err(|_error| TargetError::Unavailable)?;
    Ok(MessageId(telegram_id))
}
