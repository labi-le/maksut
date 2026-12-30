//! Bounded per-scope attention state for speakers, anchors, initiative replies, and stops.

use super::stop::TimerState;
use super::{AttentionStatus, BranchRelation, BranchScope, ReplyReceipt};
use crate::prelude::{ChatId, Duration, HashMap, MessageId, UserId, time};

/// How long an initiative reply stays open to a same-speaker clarification.
const CLARIFICATION_WINDOW_SECS: u64 = 30;
/// Maximum bot-message anchors retained by one scope.
const MAX_SCOPE_ANCHORS: usize = 16;
/// Maximum bot-message ids retained by one initiative exchange.
const MAX_INITIATIVE_MESSAGES: usize = 8;

/// One confirmed exchange anchored by a bot message.
#[derive(Clone, Copy, Debug)]
struct SpeakerExchange {
    /// Time of the last confirmed reply to this speaker.
    at: time::Instant,
    /// Bot message of the last confirmed reply to this speaker.
    last_bot_msg: MessageId,
    /// Whether that reply asked the speaker a question.
    asked_question: bool,
}

/// Bound initiative reply history for one speaker in a scope.
#[derive(Clone, Debug)]
struct InitiativeReply {
    /// Confirmed bot messages in this initiative exchange.
    bot_messages: Vec<MessageId>,
    /// Time of the last confirmed initiative reply.
    at: time::Instant,
}

/// Bounded attention entries partitioned by one branch scope.
#[derive(Default)]
struct ScopeState {
    /// Live exchanges keyed by speaker.
    speakers: HashMap<Option<UserId>, SpeakerExchange>,
    /// Confirmed non-initiative bot messages and their confirmation times.
    bot_anchors: Vec<(MessageId, time::Instant)>,
    /// Initiative replies keyed by speaker.
    initiative_replies: HashMap<Option<UserId>, InitiativeReply>,
}

impl ScopeState {
    /// Whether this scope holds no state.
    fn is_empty(&self) -> bool {
        self.speakers.is_empty()
            && self.bot_anchors.is_empty()
            && self.initiative_replies.is_empty()
    }

    /// Whether `anchor` is a retained bot message in this scope.
    fn has_anchor(&self, anchor: MessageId) -> bool {
        self.bot_anchors
            .iter()
            .any(|(existing, _)| *existing == anchor)
    }

    /// Whether `anchor` belongs to a retained initiative exchange.
    fn has_initiative_anchor(&self, anchor: MessageId) -> bool {
        self.initiative_replies
            .values()
            .any(|entry| entry.bot_messages.contains(&anchor))
    }

    /// Removes `speaker` and clears orphaned anchors when no speakers remain.
    fn remove_speaker(&mut self, speaker: Option<UserId>) -> bool {
        let removed = self.speakers.remove(&speaker).is_some();
        if self.speakers.is_empty() {
            self.bot_anchors.clear();
        }
        removed
    }
}

/// Bounded per-scope speaker exchange, initiative, and stop state.
#[derive(Default)]
pub(crate) struct AttentionState {
    /// Per-scope partitions for speaker, anchor, and clarification state.
    scopes: HashMap<BranchScope, ScopeState>,
    /// Total retained speakers across all scopes.
    speaker_count: usize,
    /// Total retained initiative replies across all scopes.
    initiative_reply_count: usize,
    /// Personal stop records and chat-wide initiative cooldowns.
    timers: TimerState,
}

impl AttentionState {
    /// Removes an empty scope partition.
    fn prune_scope(&mut self, scope: BranchScope) {
        if self.scopes.get(&scope).is_some_and(ScopeState::is_empty) {
            let _removed: Option<ScopeState> = self.scopes.remove(&scope);
        }
    }

    /// Expires speakers, anchors, and initiative replies in one scope.
    fn expire_scope(&mut self, scope: BranchScope, now: time::Instant, window: Duration) {
        let clarification = Duration::from_secs(CLARIFICATION_WINDOW_SECS);
        let Some((removed_speakers, removed_initiative)) =
            self.scopes.get_mut(&scope).map(|state| {
                let speakers_before = state.speakers.len();
                state
                    .speakers
                    .retain(|_, exchange| now.saturating_duration_since(exchange.at) < window);
                let removed_speakers = speakers_before.saturating_sub(state.speakers.len());
                if state.speakers.is_empty() {
                    state.bot_anchors.clear();
                } else {
                    state
                        .bot_anchors
                        .retain(|(_, at)| now.saturating_duration_since(*at) < window);
                }
                let initiative_before = state.initiative_replies.len();
                state
                    .initiative_replies
                    .retain(|_, entry| now.saturating_duration_since(entry.at) < clarification);
                let removed_initiative =
                    initiative_before.saturating_sub(state.initiative_replies.len());
                (removed_speakers, removed_initiative)
            })
        else {
            return;
        };
        self.speaker_count = self.speaker_count.saturating_sub(removed_speakers);
        self.initiative_reply_count = self
            .initiative_reply_count
            .saturating_sub(removed_initiative);
        self.prune_scope(scope);
    }

    /// Expires initiative replies in one scope.
    fn expire_initiative_replies(&mut self, scope: BranchScope, now: time::Instant) {
        let clarification = Duration::from_secs(CLARIFICATION_WINDOW_SECS);
        let removed = if let Some(state) = self.scopes.get_mut(&scope) {
            let before = state.initiative_replies.len();
            state
                .initiative_replies
                .retain(|_, entry| now.saturating_duration_since(entry.at) < clarification);
            before.saturating_sub(state.initiative_replies.len())
        } else {
            0
        };
        self.initiative_reply_count = self.initiative_reply_count.saturating_sub(removed);
        self.prune_scope(scope);
    }

    /// Evicts the oldest speaker exchange across all scopes at capacity.
    fn evict_oldest_speaker(&mut self) {
        let oldest = self
            .scopes
            .iter()
            .flat_map(|(scope, state)| {
                state
                    .speakers
                    .iter()
                    .map(move |(speaker, exchange)| ((*scope, *speaker), exchange.at))
            })
            .min_by_key(|&((scope, speaker), at)| (at, scope, speaker))
            .map(|((scope, speaker), _)| (scope, speaker));
        if let Some((scope, speaker)) = oldest
            && self
                .scopes
                .get_mut(&scope)
                .is_some_and(|state| state.remove_speaker(speaker))
        {
            self.speaker_count = self.speaker_count.saturating_sub(1);
            self.prune_scope(scope);
        }
    }

    /// Evicts the oldest initiative reply across all scopes at capacity.
    fn evict_oldest_initiative_reply(&mut self) {
        let oldest = self
            .scopes
            .iter()
            .flat_map(|(scope, state)| {
                state
                    .initiative_replies
                    .iter()
                    .map(move |(sender, entry)| ((*scope, *sender), entry.at))
            })
            .min_by_key(|&((scope, sender), at)| (at, scope, sender))
            .map(|((scope, sender), _)| (scope, sender));
        if let Some((scope, sender)) = oldest {
            let removed = self
                .scopes
                .get_mut(&scope)
                .and_then(|state| state.initiative_replies.remove(&sender));
            if removed.is_some() {
                self.initiative_reply_count = self.initiative_reply_count.saturating_sub(1);
                self.prune_scope(scope);
            }
        }
    }

    /// Records a non-initiative reply in its scope.
    fn record_speaker(&mut self, receipt: ReplyReceipt, now: time::Instant, limit: usize) {
        let exists = self
            .scopes
            .get(&receipt.scope)
            .is_some_and(|state| state.speakers.contains_key(&receipt.sender));
        if !exists && self.speaker_count >= limit {
            self.evict_oldest_speaker();
        }
        let state = self.scopes.entry(receipt.scope).or_default();
        if !exists {
            self.speaker_count = self.speaker_count.saturating_add(1);
        }
        let _previous: Option<SpeakerExchange> = state.speakers.insert(
            receipt.sender,
            SpeakerExchange {
                at: now,
                last_bot_msg: receipt.message_id,
                asked_question: receipt.asked_question,
            },
        );
        remember_anchor(&mut state.bot_anchors, receipt.message_id, now);
    }

    /// Records a confirmed initiative reply for clarification.
    fn record_initiative_reply(&mut self, receipt: ReplyReceipt, now: time::Instant, limit: usize) {
        let sender = receipt.sender;
        let exists = self
            .scopes
            .get(&receipt.scope)
            .is_some_and(|state| state.initiative_replies.contains_key(&sender));
        if exists {
            if let Some(entry) = self
                .scopes
                .get_mut(&receipt.scope)
                .and_then(|state| state.initiative_replies.get_mut(&sender))
            {
                remember_message(&mut entry.bot_messages, receipt.message_id);
                entry.at = now;
            }
            return;
        }
        if self.initiative_reply_count >= limit {
            self.evict_oldest_initiative_reply();
        }
        let state = self.scopes.entry(receipt.scope).or_default();
        let _previous: Option<InitiativeReply> = state.initiative_replies.insert(
            sender,
            InitiativeReply {
                bot_messages: vec![receipt.message_id],
                at: now,
            },
        );
        self.initiative_reply_count = self.initiative_reply_count.saturating_add(1);
    }

    /// Records one confirmed reply in its scope and returns whether accepted.
    pub(super) fn record_reply(
        &mut self,
        receipt: ReplyReceipt,
        now: time::Instant,
        window: Duration,
        limit: usize,
    ) -> bool {
        if !receipt.scope.verifiable() {
            return false;
        }
        if let (Some(since), Some(user)) = (receipt.since, receipt.sender)
            && self
                .timers
                .has_stop_at_or_after(receipt.scope.chat_id, user, since)
        {
            return false;
        }
        self.expire_scope(receipt.scope, now, window);
        if receipt.initiative {
            self.record_initiative_reply(receipt, now, limit);
        } else {
            self.record_speaker(receipt, now, limit);
        }
        true
    }

    /// Whether the same speaker has a recent initiative clarification window.
    pub(super) fn initiative_clarification_active(
        &mut self,
        scope: BranchScope,
        sender: Option<UserId>,
        now: time::Instant,
    ) -> bool {
        if !scope.verifiable() {
            return false;
        }
        let Some(user) = sender else {
            return false;
        };
        self.expire_initiative_replies(scope, now);
        self.scopes
            .get(&scope)
            .is_some_and(|state| state.initiative_replies.contains_key(&Some(user)))
    }

    /// Resolves one inbound message against live exchanges in its scope.
    pub(super) fn branch_relation(
        &mut self,
        scope: BranchScope,
        sender: Option<UserId>,
        now: time::Instant,
        window: Duration,
        explicit_bot_reply: Option<MessageId>,
    ) -> BranchRelation {
        if !scope.verifiable() {
            return BranchRelation::Inactive;
        }
        self.expire_scope(scope, now, window);
        let Some(state) = self.scopes.get(&scope) else {
            return BranchRelation::Inactive;
        };
        if let Some(anchor) = explicit_bot_reply {
            let known = state.has_anchor(anchor);
            if let Some(exchange) = state.speakers.get(&sender)
                && exchange.asked_question
                && (known || exchange.last_bot_msg == anchor)
            {
                return BranchRelation::SameClarification;
            }
            return if known || state.has_initiative_anchor(anchor) {
                BranchRelation::Same
            } else {
                BranchRelation::Inactive
            };
        }
        if state.speakers.is_empty() {
            return BranchRelation::Inactive;
        }
        if let Some(exchange) = state.speakers.get(&sender) {
            return if exchange.asked_question {
                BranchRelation::SameClarification
            } else {
                BranchRelation::Same
            };
        }
        if state.speakers.keys().any(Option::is_some) {
            BranchRelation::Cross
        } else {
            BranchRelation::Other
        }
    }

    /// Whether one scope has any live speaker exchange.
    pub(super) fn followup_active(
        &mut self,
        scope: BranchScope,
        now: time::Instant,
        window: Duration,
    ) -> bool {
        if !scope.verifiable() {
            return false;
        }
        self.expire_scope(scope, now, window);
        self.scopes
            .get(&scope)
            .is_some_and(|state| !state.speakers.is_empty())
    }

    /// Clears all state in one scope.
    fn clear_scope_exchanges(&mut self, scope: BranchScope) {
        let Some(state) = self.scopes.remove(&scope) else {
            return;
        };
        self.speaker_count = self.speaker_count.saturating_sub(state.speakers.len());
        self.initiative_reply_count = self
            .initiative_reply_count
            .saturating_sub(state.initiative_replies.len());
    }

    /// Removes one speaker from all exchanges in one scope.
    fn remove_speaker_exchange(&mut self, scope: BranchScope, speaker: Option<UserId>) {
        let Some(state) = self.scopes.get_mut(&scope) else {
            return;
        };
        let removed_speaker = state.remove_speaker(speaker);
        let removed_initiative = state.initiative_replies.remove(&speaker).is_some();
        let empty = state.is_empty();
        if empty {
            let _removed: Option<ScopeState> = self.scopes.remove(&scope);
        }
        if removed_speaker {
            self.speaker_count = self.speaker_count.saturating_sub(1);
        }
        if removed_initiative {
            self.initiative_reply_count = self.initiative_reply_count.saturating_sub(1);
        }
    }

    /// Records an addressed stop and removes that speaker's scoped exchanges.
    pub(super) fn record_stop(
        &mut self,
        scope: BranchScope,
        sender: Option<UserId>,
        now: time::Instant,
        limit: usize,
    ) {
        if let Some(user) = sender {
            self.timers.record_stop(scope.chat_id, user, now, limit);
        }
        match sender {
            Some(user) => self.remove_speaker_exchange(scope, Some(user)),
            None => self.clear_scope_exchanges(scope),
        }
    }

    /// Clears an old stop while preserving its stale-completion barrier.
    pub(super) fn clear_stop_before(
        &mut self,
        chat_id: ChatId,
        sender: Option<UserId>,
        before: time::Instant,
    ) {
        self.timers.clear_stop_before(chat_id, sender, before);
    }

    /// Reads the stop and initiative timers without mutating them.
    pub(super) fn attention_status(
        &self,
        chat_id: ChatId,
        sender: Option<UserId>,
        now: time::Instant,
    ) -> AttentionStatus {
        self.timers.attention_status(chat_id, sender, now)
    }

    /// Atomically claims the chat's initiative slot when not stopped or cooling.
    pub(super) fn claim_initiative(
        &mut self,
        chat_id: ChatId,
        sender: Option<UserId>,
        now: time::Instant,
        limit: usize,
    ) -> bool {
        self.timers.claim_initiative(chat_id, sender, now, limit)
    }

    /// Clears all follow-up state in one verified scope.
    pub(super) fn clear_followup(&mut self, scope: BranchScope) {
        if !scope.verifiable() {
            return;
        }
        self.clear_scope_exchanges(scope);
    }

    /// Removes one speaker's follow-up state in one verified scope.
    pub(super) fn clear_followup_for(&mut self, scope: BranchScope, speaker: Option<UserId>) {
        if !scope.verifiable() {
            return;
        }
        self.remove_speaker_exchange(scope, speaker);
    }

    /// Records a standalone `@peer` ping for `(scope, sender)`.
    pub(super) fn record_peer_ping(
        &mut self,
        scope: BranchScope,
        sender: Option<UserId>,
        now: time::Instant,
        limit: usize,
    ) {
        if let Some(user) = sender {
            self.timers.record_peer_ping(scope, user, now, limit);
        }
    }

    /// Consumes and returns whether `(scope, sender)` has an active `@peer` ping.
    pub(super) fn take_peer_ping(
        &mut self,
        scope: BranchScope,
        sender: Option<UserId>,
        now: time::Instant,
    ) -> bool {
        self.timers.take_peer_ping(scope, sender, now)
    }

    /// Clears any pending `@peer` ping for `(scope, sender)`.
    pub(super) fn clear_peer_ping(&mut self, scope: BranchScope, sender: Option<UserId>) {
        self.timers.clear_peer_ping(scope, sender);
    }
}

/// Remembers `id` in a bounded, deduplicated anchor list.
fn remember_anchor(
    anchors: &mut Vec<(MessageId, time::Instant)>,
    id: MessageId,
    now: time::Instant,
) {
    anchors.retain(|(existing, _)| *existing != id);
    if anchors.len() >= MAX_SCOPE_ANCHORS {
        let _dropped: (MessageId, time::Instant) = anchors.remove(0);
    }
    anchors.push((id, now));
}

/// Remembers `id` in a bounded, deduplicated message list.
fn remember_message(list: &mut Vec<MessageId>, id: MessageId) {
    list.retain(|existing| *existing != id);
    if list.len() >= MAX_INITIATIVE_MESSAGES {
        let _dropped: MessageId = list.remove(0);
    }
    list.push(id);
}
