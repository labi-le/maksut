//! Message editing: edit a chat message or a chosen inline message in place,
//! preferring Telegram HTML and falling back to plain text.

use crate::retryable;
use crate::*;

#[retryable(plan = Delivery, at_most_once)]
#[expect(
    clippy::used_underscore_binding,
    reason = "the retry wrapper forwards these parameters; the body never reads them"
)]
async fn edit_once(
    _ctx: AttemptCtx<'_>,
    _deadline: time::Instant,
    bot: &Bot,
    chat_id: ChatId,
    message_id: MessageId,
    text: &str,
    html: bool,
) -> Result<(), AttemptFailure<teloxide::RequestError>> {
    let request = bot.edit_message_text(chat_id, message_id, text.to_owned());
    let request_with_mode = if html {
        request.parse_mode(ParseMode::Html)
    } else {
        request
    };
    request_with_mode
        .await
        .map(|_| ())
        .map_err(rich_message::delivery_failure)
}

#[retryable(plan = Delivery, at_most_once)]
#[expect(
    clippy::used_underscore_binding,
    reason = "the retry wrapper forwards these parameters; the body never reads them"
)]
async fn edit_inline_once(
    _ctx: AttemptCtx<'_>,
    _deadline: time::Instant,
    bot: &Bot,
    inline_message_id: &str,
    text: &str,
    html: bool,
) -> Result<(), AttemptFailure<teloxide::RequestError>> {
    let request = bot.edit_message_text_inline(inline_message_id, text.to_owned());
    let request_with_mode = if html {
        request.parse_mode(ParseMode::Html)
    } else {
        request
    };
    request_with_mode
        .await
        .map(|_| ())
        .map_err(rich_message::delivery_failure)
}

/// Edits one bot message to `text`, rendering Telegram HTML and retrying
/// without `parse_mode` when the entities are rejected. Returns whether the
/// message now carries the text.
pub(crate) async fn edit_chat_chunk(
    bot: &Bot,
    chat_id: ChatId,
    message_id: MessageId,
    text: &str,
) -> bool {
    let clamped = edit_text(text);
    let deadline = rich_message::delivery_deadline();
    if let Some(html) = render_telegram_html(&clamped) {
        match edit_once(deadline, bot, chat_id, message_id, &html, true).await {
            Ok(()) => return true,
            Err(failure)
                if !failure.ambiguous && rich_message::parse_entities_rejected(&failure.error) => {}
            Err(failure) => {
                rich_message::log_send_failure("editMessageText HTML failed", &failure.error);
                return false;
            }
        }
    }
    match edit_once(deadline, bot, chat_id, message_id, &clamped, false).await {
        Ok(()) => true,
        Err(failure) => {
            rich_message::log_send_failure("editMessageText plain failed", &failure.error);
            false
        }
    }
}

/// Edits an inline message (the one Telegram sent for a chosen inline result).
/// The 48-hour edit window starts when that message was sent.
pub(crate) async fn edit_inline_text(bot: &Bot, inline_message_id: &str, text: &str) -> bool {
    let clamped = edit_text(text);
    let deadline = rich_message::delivery_deadline();
    if let Some(html) = render_telegram_html(&clamped) {
        match edit_inline_once(deadline, bot, inline_message_id, &html, true).await {
            Ok(()) => return true,
            Err(failure)
                if !failure.ambiguous && rich_message::parse_entities_rejected(&failure.error) => {}
            Err(failure) => {
                rich_message::log_send_failure(
                    "inline editMessageText HTML failed",
                    &failure.error,
                );
                return false;
            }
        }
    }
    match edit_inline_once(deadline, bot, inline_message_id, &clamped, false).await {
        Ok(()) => true,
        Err(failure) => {
            rich_message::log_send_failure("inline editMessageText plain failed", &failure.error);
            false
        }
    }
}

/// Telegram rejects an edit above 4096 characters; the marker tells the reader
/// the answer was cut instead of ending mid-sentence in silence.
///
/// The clamp must not sit below `chat.reply_max_chars` (validated up to 4096),
/// or a chunk that already fits in one edit would silently lose its tail.
pub(crate) fn edit_text(text: &str) -> String {
    const EDIT_MAX_CHARS: usize = 4096;
    if text.chars().count() <= EDIT_MAX_CHARS {
        return text.to_owned();
    }
    let mut clamped = truncate_text(text, EDIT_MAX_CHARS - 1);
    clamped.push('…');
    clamped
}
