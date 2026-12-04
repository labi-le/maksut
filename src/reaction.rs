use crate::*;

/// Marks the message a lookup is working on, so the sender sees the request was
/// picked up before the answer arrives.
pub(crate) fn mark_lookup(bot: &Bot, chat_id: ChatId, message_id: MessageId) {
    // Best effort: a slow reaction must not delay the lookup.
    let bot_clone = bot.clone();
    let _reaction: JoinHandle<()> = tokio::spawn(async move {
        drop(
            bot_clone
                .set_message_reaction(chat_id, message_id)
                .reaction(vec![ReactionType::Emoji {
                    emoji: "👀".to_owned(),
                }])
                .await,
        );
    });
}
