//! Bounded per-chat attention, follow-up, and initiative state.

use crate::ChatConfig;
use crate::prelude::{ChatId, Duration, Message, MessageId, UserId, config, time};
use crate::reply_target::{self, TopicKey};

/// Scoped attention storage implementation.
mod state;
/// Stop timers and initiative cooldown methods.
mod stop;

pub(crate) use state::AttentionState;

/// How a branch scope identifies its chat topic.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum TopicTag {
    /// Non-forum chat scope.
    NonForum,
    /// Verified forum topic id.
    Forum(i32),
    /// Forum message whose topic cannot be verified.
    Unverifiable,
}

/// Chat and verified forum topic that scope one attention branch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct BranchScope {
    /// Telegram chat id.
    chat_id: ChatId,
    /// Verified topic tag.
    topic: TopicTag,
}

impl BranchScope {
    /// Derives the scope of one Telegram message from its chat and topic.
    pub(crate) fn from_message(message: &Message) -> Self {
        Self::from_topic(message.chat.id, reply_target::topic_key(message))
    }

    /// Builds the scope of one chat and its verified topic key.
    pub(crate) const fn from_topic(chat_id: ChatId, topic: TopicKey) -> Self {
        match topic {
            TopicKey::NonForum => Self::non_forum(chat_id),
            TopicKey::Forum(id) => Self {
                chat_id,
                topic: TopicTag::Forum(id),
            },
            TopicKey::Unverifiable => Self {
                chat_id,
                topic: TopicTag::Unverifiable,
            },
        }
    }

    /// Builds the scope of a chat without forum topics.
    pub(crate) const fn non_forum(chat_id: ChatId) -> Self {
        Self {
            chat_id,
            topic: TopicTag::NonForum,
        }
    }

    /// Whether this scope identifies a verifiable chat or forum topic.
    const fn verifiable(self) -> bool {
        !matches!(self.topic, TopicTag::Unverifiable)
    }
}

/// Confirmed delivery of one bot reply for attention tracking.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ReplyReceipt {
    /// Chat and topic containing the exchange.
    pub scope: BranchScope,
    /// Actual Telegram id of the delivered bot message.
    pub message_id: MessageId,
    /// Human participant whose turn produced the reply.
    pub sender: Option<UserId>,
    /// Whether the delivered turn was an unsolicited intervention.
    pub initiative: bool,
    /// Admission time of the turn; a later stop rejects this completion.
    pub since: Option<time::Instant>,
    /// Whether the confirmed delivered reply asked the sender a question.
    pub asked_question: bool,
}

/// How an inbound message relates to live speaker exchanges in its chat and topic.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BranchRelation {
    /// No live exchange exists in this scope.
    Inactive,
    /// The sender has an active exchange or replied to a recent bot anchor in this scope.
    Same,
    /// The sender's last confirmed reply in this scope asked a clarification question.
    SameClarification,
    /// Another known participant has a live exchange in this scope.
    Cross,
    /// Only an unattributed participant has a live exchange in this scope.
    Other,
}

impl BranchRelation {
    /// Whether any exchange is live in this scope.
    pub(crate) const fn active(self) -> bool {
        !matches!(self, Self::Inactive)
    }

    /// Whether the exchange belongs to this sender.
    pub(crate) const fn same(self) -> bool {
        matches!(self, Self::Same | Self::SameClarification)
    }

    /// Whether this sender's exchange last asked them a clarification question.
    pub(crate) const fn clarification(self) -> bool {
        matches!(self, Self::SameClarification)
    }

    /// Whether the live exchange belongs to another known participant.
    pub(crate) const fn cross(self) -> bool {
        matches!(self, Self::Cross)
    }
}

/// What the router may do with an unaddressed message right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AttentionStatus {
    /// The sender is still inside a 60-second stop suppression.
    pub stop_suppressed: bool,
    /// The group's unsolicited-intervention slot is still cooling down.
    pub initiative_cooling: bool,
}

/// Configured follow-up exchange expiration window.
fn followup_window() -> Duration {
    Duration::from_secs(config().chat.followup_window_secs)
}

/// Configured global attention-entry cap.
fn active_limit() -> usize {
    config().chat.max_active_chats
}

/// Records one confirmed delivered reply and returns whether it was accepted.
pub(crate) async fn record_reply(chat: &ChatConfig, receipt: ReplyReceipt) -> bool {
    record_reply_at(chat, receipt, time::Instant::now()).await
}

/// Records one confirmed delivered reply at an explicit clock instant.
pub(crate) async fn record_reply_at(
    chat: &ChatConfig,
    receipt: ReplyReceipt,
    now: time::Instant,
) -> bool {
    let window = followup_window();
    let limit = active_limit();
    let mut state = chat.attention.lock().await;
    state.record_reply(receipt, now, window, limit)
}

/// Whether a same-speaker initiative reply recently left a clarification window open.
pub(crate) async fn initiative_clarification_active(
    chat: &ChatConfig,
    scope: BranchScope,
    sender: Option<UserId>,
) -> bool {
    let mut state = chat.attention.lock().await;
    state.initiative_clarification_active(scope, sender, time::Instant::now())
}

/// Resolves how one inbound message relates to live exchanges in its chat and topic.
pub(crate) async fn branch_relation(
    chat: &ChatConfig,
    scope: BranchScope,
    sender: Option<UserId>,
    explicit_bot_reply: Option<MessageId>,
) -> BranchRelation {
    let window = followup_window();
    let mut state = chat.attention.lock().await;
    state.branch_relation(
        scope,
        sender,
        time::Instant::now(),
        window,
        explicit_bot_reply,
    )
}

/// Whether `scope` has any live follow-up exchange.
pub(crate) async fn followup_active(chat: &ChatConfig, scope: BranchScope) -> bool {
    let window = followup_window();
    let mut state = chat.attention.lock().await;
    state.followup_active(scope, time::Instant::now(), window)
}

/// Forgets follow-up exchanges and clarification windows in `scope`.
pub(crate) async fn clear_followup(chat: &ChatConfig, scope: BranchScope) {
    let mut state = chat.attention.lock().await;
    state.clear_followup(scope);
}

/// Forgets `speaker`'s exchange and clarification window in `scope`.
pub(crate) async fn clear_followup_for(
    chat: &ChatConfig,
    scope: BranchScope,
    speaker: Option<UserId>,
) {
    let mut state = chat.attention.lock().await;
    state.clear_followup_for(scope, speaker);
}

/// Records an addressed stop and clears only that speaker's exchange in `scope`.
pub(crate) async fn record_stop_at(
    chat: &ChatConfig,
    scope: BranchScope,
    sender: Option<UserId>,
    now: time::Instant,
) {
    let limit = active_limit();
    let mut state = chat.attention.lock().await;
    state.record_stop(scope, sender, now, limit);
}

/// Clears an old stop for new messages while keeping its stale-completion barrier.
pub(crate) async fn clear_stop_before(
    chat: &ChatConfig,
    chat_id: ChatId,
    sender: Option<UserId>,
    before: time::Instant,
) {
    let mut state = chat.attention.lock().await;
    state.clear_stop_before(chat_id, sender, before);
}

/// Reads the stop and initiative timers without mutating them.
pub(crate) async fn attention_status(
    chat: &ChatConfig,
    chat_id: ChatId,
    sender: Option<UserId>,
    now: time::Instant,
) -> AttentionStatus {
    let state = chat.attention.lock().await;
    state.attention_status(chat_id, sender, now)
}

/// Atomically claims the group's unsolicited-intervention slot.
pub(crate) async fn claim_initiative_at(
    chat: &ChatConfig,
    chat_id: ChatId,
    sender: Option<UserId>,
    now: time::Instant,
) -> bool {
    let limit = active_limit();
    let mut state = chat.attention.lock().await;
    state.claim_initiative(chat_id, sender, now, limit)
}

/// Records a standalone `@peer` ping for `(scope, sender)`.
pub(crate) async fn record_peer_ping_at(
    chat: &ChatConfig,
    scope: BranchScope,
    sender: Option<UserId>,
    now: time::Instant,
) {
    let limit = active_limit();
    let mut state = chat.attention.lock().await;
    state.record_peer_ping(scope, sender, now, limit);
}

/// Consumes and returns whether `(scope, sender)` has an active `@peer` ping.
pub(crate) async fn take_peer_ping_at(
    chat: &ChatConfig,
    scope: BranchScope,
    sender: Option<UserId>,
    now: time::Instant,
) -> bool {
    let mut state = chat.attention.lock().await;
    state.take_peer_ping(scope, sender, now)
}

/// Clears any pending `@peer` ping for `(scope, sender)`.
pub(crate) async fn clear_peer_ping(chat: &ChatConfig, scope: BranchScope, sender: Option<UserId>) {
    let mut state = chat.attention.lock().await;
    state.clear_peer_ping(scope, sender);
}
