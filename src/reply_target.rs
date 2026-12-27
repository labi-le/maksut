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

/// Deterministic notice prepended when the selected old message cannot be used.
const TARGET_UNAVAILABLE_NOTE: &str = "Не удалось привязать ответ к выбранному сообщению: оригинал недоступен, отвечаю на текущий вопрос.";

/// Where the delivered answer is anchored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReplyAnchor {
    /// The triggering message, with the existing allow-missing behavior.
    Current,
    /// A revalidated old message in the same chat and forum topic.
    Target(MessageId),
    /// A target was selected but failed validation; answer the current message.
    Fallback,
}

impl ReplyAnchor {
    /// Only ordinary replies may publish long text to `telegra.ph`.
    pub(crate) const fn may_publish(self) -> bool {
        matches!(self, Self::Current)
    }
}

/// Reply options for one resolved anchor.
pub(crate) fn reply_options(
    anchor: ReplyAnchor,
    reply_to: MessageId,
    allow_missing: bool,
    thread_id: Option<i32>,
) -> rich_message::ReplyOptions {
    rich_message::ReplyOptions {
        reply_to: Some(reply_to),
        allow_missing,
        thread_id,
        publish: anchor.may_publish(),
    }
}

/// Prepends the deterministic unavailable-target notice without touching the
/// model text when it is empty.
fn prepend_target_note(text: &mut String) {
    if text.trim().is_empty() {
        text.push_str(TARGET_UNAVAILABLE_NOTE);
        return;
    }
    let mut combined = String::with_capacity(
        TARGET_UNAVAILABLE_NOTE
            .len()
            .saturating_add(2)
            .saturating_add(text.len()),
    );
    combined.push_str(TARGET_UNAVAILABLE_NOTE);
    combined.push_str("\n\n");
    combined.push_str(text);
    *text = combined;
}

/// Resolves the selected target row to a Telegram message id for this turn.
pub(crate) async fn resolve_reply_anchor(
    cfg: &Settings,
    message: &Message,
    topic_key: TopicKey,
    reply: &mut ChatReply,
) -> ReplyAnchor {
    let anchor = match reply.reply_target.take() {
        None => ReplyAnchor::Current,
        Some(row_id) => match resolve(
            &cfg.database,
            message.chat.id,
            message.id.0,
            topic_key,
            row_id,
        )
        .await
        {
            Ok(target) => ReplyAnchor::Target(target),
            Err(error) => {
                tracing::info!(reason = error.message(), "chat reply target unavailable");
                ReplyAnchor::Fallback
            }
        },
    };
    if matches!(anchor, ReplyAnchor::Fallback) {
        prepend_target_note(&mut reply.text);
    }
    anchor
}

/// Sends the reply text for the resolved anchor, retrying once on the current
/// message when Telegram reports the chosen old message missing.
pub(crate) async fn deliver_text_for_anchor(
    bot: &Bot,
    message: &Message,
    cfg: &Settings,
    reply: &mut ChatReply,
    anchor: ReplyAnchor,
    stub: Option<MessageId>,
    thread_id: Option<i32>,
) -> bool {
    match anchor {
        ReplyAnchor::Target(target) => {
            let delivery = chat_delivery::deliver_text_to(
                bot,
                message,
                cfg,
                reply,
                reply_options(anchor, target, false, thread_id),
            )
            .await;
            if delivery.target_missing && delivery.first.is_none() {
                tracing::info!("chat reply target missing at send; replying to current message");
                prepend_target_note(&mut reply.text);
                chat_delivery::deliver_text_to(
                    bot,
                    message,
                    cfg,
                    reply,
                    reply_options(anchor, message.id, true, thread_id),
                )
                .await
                .first
                .is_some()
            } else {
                delivery.first.is_some()
            }
        }
        ReplyAnchor::Current | ReplyAnchor::Fallback => {
            chat_delivery::deliver_text_with_stub(bot, message, cfg, reply, anchor, stub, thread_id)
                .await
        }
    }
}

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

/// Topic scope stored in `chat_messages.thread_id` on `user` rows.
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
    if current_topic_key == TopicKey::Unverifiable {
        return Err(TargetError::WrongTopic);
    }
    let row: Option<(i64, Option<i64>)> = sqlx::query_as(
        "SELECT m.message_id, m.thread_id FROM chat_messages m \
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
    let Some((raw_telegram_id, target_thread)) = row else {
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
    Ok(MessageId(telegram_id))
}
