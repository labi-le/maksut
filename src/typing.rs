use crate::prelude::*;
use teloxide::types::ChatAction;
use tokio::task::JoinHandle;

/// Aborts the wrapped task when dropped, so a keepalive never outlives its turn.
pub(crate) struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Refreshes the typing action until dropped; the interval is
/// `chat.typing_keepalive_secs`, so a long tool loop still looks alive.
pub(crate) fn spawn_typing_keepalive(bot: Bot, chat_id: ChatId) -> AbortOnDrop {
    AbortOnDrop(tokio::spawn(async move {
        drop(bot.send_chat_action(chat_id, ChatAction::Typing).await);
        let interval = Duration::from_secs(config().chat.typing_keepalive_secs);
        loop {
            time::sleep(interval).await;
            let ok = bot
                .send_chat_action(chat_id, ChatAction::Typing)
                .await
                .is_ok();
            tracing::trace!(chat_id = chat_id.0, ok, "typing keepalive tick");
            if !ok {
                break;
            }
        }
    }))
}
