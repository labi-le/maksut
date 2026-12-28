//! One verified reply destination shared by text, sticker, media and attachments.

use crate::chat_delivery::ReplyAnchor;
use crate::*;

/// Turn-local anchor plus the canonical selection it came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ActionAnchor {
    /// Resolved anchor for this turn.
    pub anchor: ReplyAnchor,
    /// Canonical row id preserved before the anchor took it.
    pub selected_row: Option<i64>,
    /// Telegram chat of the turn.
    pub chat_id: ChatId,
    /// Telegram id of the triggering message.
    pub trigger_message_id: i32,
    /// Topic scope verified for the turn.
    pub topic: reply_target::TopicKey,
    /// Forum thread id used for sending.
    pub thread_id: Option<i32>,
    /// Whether the last reply-target selection attempt was rejected.
    pub selection_rejected: bool,
}

/// Revalidated destination for one side-effecting action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ActionDestination {
    /// Telegram message the action replies to.
    pub reply_to: MessageId,
    /// Whether Telegram may send without the parent.
    pub allow_missing: bool,
    /// Forum thread id used for sending.
    pub thread_id: Option<i32>,
    /// Canonical selected row id, when the anchor is a selection.
    pub selected_row: Option<i64>,
}

impl ActionAnchor {
    /// Builds the shared anchor from the turn message and resolved selection.
    pub(crate) fn for_turn(
        message: &Message,
        anchor: ReplyAnchor,
        selected_row: Option<i64>,
    ) -> Self {
        Self {
            anchor,
            selected_row,
            chat_id: message.chat.id,
            trigger_message_id: message.id.0,
            topic: reply_target::topic_key(message),
            thread_id: reply_target::message_thread_id(message),
            selection_rejected: false,
        }
    }

    /// Marks the last target selection attempt as rejected.
    pub(crate) const fn with_selection_rejected(mut self, rejected: bool) -> Self {
        self.selection_rejected = rejected;
        self
    }

    /// Rechecks the selected row and returns the addressable destination.
    ///
    /// # Errors
    ///
    /// Returns [`reply_target::TargetError`] when a selected row is missing,
    /// stale, forgotten, in another topic, or the selection already failed.
    pub(crate) async fn destination(
        &self,
        pool: &SqlitePool,
    ) -> Result<ActionDestination, reply_target::TargetError> {
        if self.selection_rejected {
            return Err(reply_target::TargetError::Unavailable);
        }
        match self.anchor {
            ReplyAnchor::Current => Ok(ActionDestination {
                reply_to: MessageId(self.trigger_message_id),
                allow_missing: true,
                thread_id: self.thread_id,
                selected_row: None,
            }),
            ReplyAnchor::Target(expected) => {
                let row = self
                    .selected_row
                    .ok_or(reply_target::TargetError::Unavailable)?;
                let resolved = reply_target::resolve(
                    pool,
                    self.chat_id,
                    self.trigger_message_id,
                    self.topic,
                    row,
                )
                .await?;
                if resolved != expected {
                    return Err(reply_target::TargetError::Unavailable);
                }
                Ok(ActionDestination {
                    reply_to: resolved,
                    allow_missing: false,
                    thread_id: self.thread_id,
                    selected_row: Some(row),
                })
            }
            ReplyAnchor::Fallback => Err(reply_target::TargetError::Unavailable),
        }
    }
}
