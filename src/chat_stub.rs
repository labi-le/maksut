use crate::*;
use tokio::sync::Mutex;

/// Placeholder sent on the first progress phase; the turn replaces this same
/// message with the answer instead of sending a second one.
pub(crate) const STUB_TEXT: &str = "💭";

/// Minimum gap between two progress edits of one stub. A tool can finish
/// several phases in a burst and Telegram throttles repeated edits.
const PROGRESS_EDIT_INTERVAL: Duration = Duration::from_millis(1_200);

/// Deadline for the lazy stub send or one progress edit.
///
/// A stalled Telegram request costs at most this delay, and the first failure
/// latches `broken`, so every later phase skips the edit. Progress edits stay
/// out of the research pass budget (`run_search_pass` spends it only on query
/// waits), so this deadline bounds the delay and never turns a finished pass
/// into `timed_out`.
const PROGRESS_EDIT_TIMEOUT: Duration = Duration::from_secs(2);

/// Publishes tool-turn phases into one lazily created reply message.
pub(crate) struct TurnProgress {
    /// Bot that owns the stub message.
    bot: Bot,
    /// Chat that holds the stub.
    chat_id: ChatId,
    /// Inbound message the stub replies to.
    reply_to: MessageId,
    /// Current forum topic of the inbound message, kept for the stub send.
    thread_id: Option<i32>,
    /// Serializes creation and edits so concurrent phases cannot duplicate the stub.
    inner: Mutex<ProgressState>,
}

/// State of one stub writer: the last text and attempt, plus the latch that
/// stops progress after a failed or stalled edit.
#[derive(Default)]
struct ProgressState {
    /// Receipt of the first successfully sent stub, including its confirmed parent.
    receipt: Option<rich_message::MessageReceipt>,
    /// Text of the last requested edit.
    text: Option<String>,
    /// When the last edit was attempted; `None` before the first one.
    edited_at: Option<time::Instant>,
    /// Set after the first failed or timed-out edit; blocks further progress.
    broken: bool,
}

/// How one phase interacts with the throttle and with an absent stub.
#[derive(Clone, Copy)]
enum EditMode {
    /// Drop edits that arrive faster than `PROGRESS_EDIT_INTERVAL`.
    Throttled,
    /// Bypass the interval; a tool's first phase uses this on tool boundaries.
    Forced,
    /// Bypass the interval but never create a stub that does not exist.
    Existing,
}

impl TurnProgress {
    /// Creates a writer that does not touch Telegram until the first phase.
    pub(crate) fn new(
        bot: Bot,
        chat_id: ChatId,
        reply_to: MessageId,
        thread_id: Option<i32>,
    ) -> Self {
        Self {
            bot,
            chat_id,
            reply_to,
            thread_id,
            inner: Mutex::new(ProgressState::default()),
        }
    }

    /// Returns the confirmed receipt of the stub when one existed.
    pub(crate) async fn receipt(&self) -> Option<rich_message::MessageReceipt> {
        self.inner.lock().await.receipt
    }

    /// Publishes a mid-tool phase, dropping repeats and edits that arrive
    /// faster than `PROGRESS_EDIT_INTERVAL`.
    pub(crate) async fn show(&self, text: &str) {
        self.edit(text, EditMode::Throttled).await;
    }

    /// Publishes the first phase of a tool, bypassing the interval so a new
    /// action replaces a stale «Обрабатываю результаты» line immediately.
    pub(crate) async fn begin(&self, text: &str) {
        self.edit(text, EditMode::Forced).await;
    }

    /// Publishes a phase between tool rounds or the terminal phase, bypassing
    /// the interval and doing nothing when no stub exists yet.
    pub(crate) async fn transition(&self, text: &str) {
        self.edit(text, EditMode::Existing).await;
    }

    /// Publishes the terminal phase; unlike `begin`, never creates a stub.
    pub(crate) async fn finish(&self, text: &str) {
        self.edit(text, EditMode::Existing).await;
    }

    /// Shared path of every phase publication.
    async fn edit(&self, text: &str, mode: EditMode) {
        let phase = tool_progress::phase_text(text);
        if phase.is_empty() {
            return;
        }
        let mut state = self.inner.lock().await;
        if state.broken || state.text.as_deref() == Some(phase.as_str()) {
            return;
        }
        if matches!(mode, EditMode::Existing) && state.receipt.is_none() {
            return;
        }
        if matches!(mode, EditMode::Throttled)
            && state
                .edited_at
                .is_some_and(|edited_at| edited_at.elapsed() < PROGRESS_EDIT_INTERVAL)
        {
            return;
        }
        state.text = Some(phase.clone());
        state.edited_at = Some(time::Instant::now());
        let stub_message = if let Some(receipt) = state.receipt {
            MessageId(receipt.message_id)
        } else {
            let sent = time::timeout(
                PROGRESS_EDIT_TIMEOUT,
                rich_message::send_chat_chunk_with_receipt(
                    &self.bot,
                    self.chat_id,
                    self.reply_to,
                    self.thread_id,
                    STUB_TEXT,
                    true,
                    None,
                ),
            )
            .await;
            let Ok(Some(receipt)) = sent else {
                state.broken = true;
                tracing::debug!("thinking progress stub send failed");
                return;
            };
            state.receipt = Some(receipt);
            MessageId(receipt.message_id)
        };
        let edited = time::timeout(
            PROGRESS_EDIT_TIMEOUT,
            message_edit::edit_chat_chunk(&self.bot, self.chat_id, stub_message, &phase),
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
