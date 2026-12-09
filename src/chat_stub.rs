use crate::*;

/// The placeholder shown while the model works; a chat turn replaces this same
/// message with the answer instead of sending a second one.
const STUB_TEXT: &str = "думаю…";

/// Sends the «думаю» reply stub. A failure is not fatal: the turn then delivers
/// its reply the ordinary way.
pub(crate) async fn send(bot: &Bot, message: &Message) -> Option<MessageId> {
    rich_message::send_chat_chunk(bot, message.chat.id, message.id, STUB_TEXT, true, None)
        .await
        .map(MessageId)
}

/// Removes a stub whose turn produced nothing to show. Telegram only lets the
/// bot delete its own messages; a failure is logged and ignored.
pub(crate) async fn discard(bot: &Bot, chat_id: ChatId, stub: Option<MessageId>) {
    let Some(message_id) = stub else {
        return;
    };
    if bot.delete_message(chat_id, message_id).await.is_err() {
        tracing::debug!(message_id = message_id.0, "thinking stub not deleted");
    }
}
