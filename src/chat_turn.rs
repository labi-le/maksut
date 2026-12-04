use crate::chat_media::ChatImage;
use crate::{Bot, ChatId, Effort, FileId, RouterMode, UserId, research_attachments, self_improve};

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
    /// Attached image, when the message carries one.
    pub image: Option<&'turn ChatImage>,
    /// Tier resolved by the `auto` judge before the model slot was taken.
    ///
    /// `None` for a fixed mode, vision turns, blank prompts, and `auto` turns
    /// the judge skipped because it had no classifier or a pinned ceiling.
    pub effort: Option<Effort>,
    /// Whether this turn continues an active follow-up window.
    pub followup: bool,
    /// Whether the turn should answer with a sticker.
    pub sticker_mode: bool,
    /// Effective router mode resolved for this message before the gate; the
    /// prompt and the decision read one value, not two resolutions.
    pub router_mode: RouterMode,
    /// Quoted text of the replied-to message, when available.
    pub reply_context: Option<&'turn str>,
    /// Bot identity the turn speaks for, when known.
    pub bot: Option<&'turn Bot>,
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
}
