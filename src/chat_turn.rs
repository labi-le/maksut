use crate::chat_media::ChatImage;
use crate::media_send::PendingArchivedMedia;
use crate::{Bot, ChatId, Effort, FileId, RouterMode, UserId, research_attachments, self_improve};
use tokio::time::Instant;

/// Delivery and isolation mode of one chat turn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum TurnMode {
    /// Ordinary inbound chat message.
    #[default]
    Chat,
    /// Reply should pick a sticker.
    Sticker,
    /// Unattended scheduled task run with restricted tools and no chat state.
    Scheduled,
}

impl TurnMode {
    /// Mode for an ordinary chat turn with an optional sticker decision.
    pub(crate) const fn from_sticker(sticker: bool) -> Self {
        if sticker { Self::Sticker } else { Self::Chat }
    }

    /// Whether the turn should answer with a sticker.
    pub(crate) const fn is_sticker(self) -> bool {
        matches!(self, Self::Sticker)
    }

    /// Whether the turn is an unattended scheduled task run.
    pub(crate) const fn is_scheduled(self) -> bool {
        matches!(self, Self::Scheduled)
    }
}

/// Resolved inbound text handed from the handler to the chat pipeline.
pub(crate) struct InboundText<'turn> {
    /// Text after voice and document resolution.
    pub text: &'turn str,
    /// Whether raw user text/caption was blank and resolution added no meaningful content.
    pub original_prompt_blank: bool,
}

/// One inbound chat message plus who sent it.
pub(crate) struct ChatTurn<'turn> {
    /// Chat the message arrived in.
    pub chat_id: ChatId,
    /// User who sent the message.
    pub user_id: UserId,
    /// Display name of the sender.
    pub sender_name: &'turn str,
    /// Telegram username of the sender, when public.
    pub username: Option<&'turn str>,
    /// Identifier of this message inside the chat.
    pub message_id: i32,
    /// User the message replies to, when it is a reply.
    pub reply_user_id: Option<UserId>,
    /// Whether the sender owns the bot.
    pub owner: bool,
    /// Text the turn answers.
    pub prompt: &'turn str,
    /// Whether the original user prompt was blank before media/error substitutions.
    pub original_prompt_blank: bool,
    /// Attached image, when the message carries one.
    pub image: Option<&'turn ChatImage>,
    /// Tier resolved by the `auto` judge before the model slot was taken.
    ///
    /// `None` for a fixed mode, vision turns, blank prompts, and `auto` turns
    /// the judge skipped because it had no classifier or a pinned ceiling.
    pub effort: Option<Effort>,
    /// Whether this turn continues an active follow-up window.
    pub followup: bool,
    /// Delivery and isolation mode of this turn.
    pub mode: TurnMode,
    /// Effective router mode resolved for this message before the gate; the
    /// prompt and the decision read one value, not two resolutions.
    pub router_mode: RouterMode,
    /// Quoted text of the replied-to message, when available.
    pub reply_context: Option<&'turn str>,
    /// Bot identity the turn speaks for, when known.
    pub bot: Option<&'turn Bot>,
}

impl ChatTurn<'_> {
    /// Effort used for a round: sticker turns are capped at low.
    pub(crate) const fn round_effort(&self) -> Option<Effort> {
        if self.mode.is_sticker() {
            Some(Effort::Low)
        } else {
            self.effort
        }
    }
}

/// Everything a turn produces before delivery.
#[derive(Default)]
pub(crate) struct ChatReply {
    /// Reply text.
    pub text: String,
    /// Sticker chosen instead of, or in addition to, the text.
    pub sticker: Option<FileId>,
    /// Self-improvement decision awaiting the owner's approval.
    pub decision: Option<self_improve::PendingDecision>,
    /// Whether the turn proposed a feature.
    pub proposed_feature: bool,
    /// Files the turn attaches after the reply text (from `research` or
    /// `read_url`), already bounded by `research.max_attachments`.
    pub attachments: Vec<research_attachments::ResearchAttachment>,
    /// Whether the turn passes the reply gate.
    pub pass: bool,
    /// Whether this was an unsolicited group intervention.
    pub initiative: bool,
    /// Moment the message was admitted, used to detect a stop issued during generation.
    pub started_at: Option<Instant>,
    /// SQLite row id selected from `chat_search` to anchor the final reply, if
    /// any. Revalidated right before delivery.
    pub reply_target: Option<i64>,
    /// Outcome of the last reply-target selection attempt.
    pub reply_target_rejection: ReplyTargetRejection,
    /// Archived media waiting for the final reply anchor, in call order.
    pub pending_media: Vec<PendingArchivedMedia>,
}

/// Whether the last reply-target selection attempt was rejected.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ReplyTargetRejection {
    /// No rejected selection.
    #[default]
    NotRejected,
    /// The last selection attempt failed validation.
    Rejected,
}

impl ReplyTargetRejection {
    /// Whether the last selection attempt failed validation.
    pub(crate) const fn is_rejected(self) -> bool {
        matches!(self, Self::Rejected)
    }
}

impl From<bool> for ReplyTargetRejection {
    fn from(rejected: bool) -> Self {
        if rejected {
            Self::Rejected
        } else {
            Self::NotRejected
        }
    }
}
