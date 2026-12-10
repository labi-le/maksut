use crate::*;
use tokio::sync::Mutex;

/// Placeholder sent on the first research phase; the turn replaces this same
/// message with the answer instead of sending a second one.
pub(crate) const STUB_TEXT: &str = "💭";

/// Minimum gap between two progress edits of one stub. Research can finish
/// several queries in a burst and Telegram throttles repeated edits.
const PROGRESS_EDIT_INTERVAL: Duration = Duration::from_millis(1_200);

/// Deadline for the lazy stub send or one progress edit.
///
/// A stalled Telegram request costs at most this delay, and the first failure
/// latches `broken`, so every later phase skips the edit. Progress edits stay
/// out of the research pass budget (`run_search_pass` spends it only on query
/// waits), so this deadline bounds the delay and never turns a finished pass
/// into `timed_out`.
const PROGRESS_EDIT_TIMEOUT: Duration = Duration::from_secs(2);

/// Publishes research phases into one lazily created reply message.
pub(crate) struct ThinkingProgress {
    /// Bot that owns the stub message.
    bot: Bot,
    /// Chat that holds the stub.
    chat_id: ChatId,
    /// Inbound message the stub replies to.
    reply_to: MessageId,
    /// Serializes creation and edits so concurrent phases cannot duplicate the stub.
    inner: Mutex<ProgressState>,
}

/// State of one stub writer: the last text and attempt, plus the latch that
/// stops progress after a failed or stalled edit.
#[derive(Default)]
struct ProgressState {
    /// Set only after the first research phase successfully sends the stub.
    message_id: Option<MessageId>,
    /// Text of the last requested edit.
    text: Option<String>,
    /// When the last edit was attempted; `None` before the first one.
    edited_at: Option<time::Instant>,
    /// Set after the first failed or timed-out edit; blocks further progress.
    broken: bool,
}

impl ThinkingProgress {
    /// Creates a writer that does not touch Telegram until the first phase.
    pub(crate) fn new(bot: Bot, chat_id: ChatId, reply_to: MessageId) -> Self {
        Self {
            bot,
            chat_id,
            reply_to,
            inner: Mutex::new(ProgressState::default()),
        }
    }

    /// Returns the stub created by research, if any phase was published.
    pub(crate) async fn message_id(&self) -> Option<MessageId> {
        self.inner.lock().await.message_id
    }

    /// Publishes a mid-pass phase, dropping repeats and edits that arrive
    /// faster than `PROGRESS_EDIT_INTERVAL`.
    pub(crate) async fn show(&self, text: &str) {
        self.edit(text, false).await;
    }

    /// Publishes the terminal phase, bypassing the interval so the stub stops
    /// showing a mid-pass counter right before the answer replaces it.
    pub(crate) async fn show_final(&self, text: &str) {
        self.edit(text, true).await;
    }

    /// Shared path of `show` and `show_final`; `force` bypasses the interval.
    async fn edit(&self, text: &str, force: bool) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        let mut state = self.inner.lock().await;
        if state.broken || state.text.as_deref() == Some(trimmed) {
            return;
        }
        if !force
            && state
                .edited_at
                .is_some_and(|edited_at| edited_at.elapsed() < PROGRESS_EDIT_INTERVAL)
        {
            return;
        }
        state.text = Some(trimmed.to_owned());
        state.edited_at = Some(time::Instant::now());
        let stub_message = if let Some(message_id) = state.message_id {
            message_id
        } else {
            let sent = time::timeout(
                PROGRESS_EDIT_TIMEOUT,
                rich_message::send_chat_chunk(
                    &self.bot,
                    self.chat_id,
                    self.reply_to,
                    STUB_TEXT,
                    true,
                    None,
                ),
            )
            .await;
            let Ok(Some(created)) = sent else {
                state.broken = true;
                tracing::debug!("thinking progress stub send failed");
                return;
            };
            state.message_id = Some(MessageId(created));
            MessageId(created)
        };
        let edited = time::timeout(
            PROGRESS_EDIT_TIMEOUT,
            message_edit::edit_chat_chunk(&self.bot, self.chat_id, stub_message, trimmed),
        )
        .await;
        if !matches!(edited, Ok(true)) {
            state.broken = true;
            drop(state);
            tracing::debug!(message_id = stub_message.0, "thinking progress edit failed");
        }
    }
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
