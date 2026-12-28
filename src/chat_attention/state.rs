//! Bounded per-scope attention state for branches, initiative replies, and stops.

use super::stop::TimerState;
use super::{AttentionStatus, BranchRelation, BranchScope, ReplyReceipt};
use crate::prelude::{ChatId, Duration, HashMap, MessageId, UserId, time};

/// How long an initiative reply stays open to a same-speaker clarification.
const CLARIFICATION_WINDOW_SECS: u64 = 30;
/// Maximum participants retained by one branch.
const MAX_BRANCH_PARTICIPANTS: usize = 8;
/// Maximum message references retained by one branch.
const MAX_BRANCH_MESSAGES: usize = 8;

/// One confirmed exchange anchored by a bot message.
#[derive(Clone, Debug)]
struct Branch {
    /// Human participants confirmed in this branch.
    participants: Vec<Option<UserId>>,
    /// Confirmed bot messages anchoring this branch.
    bot_messages: Vec<MessageId>,
    /// Inbound messages that produced confirmed replies in this branch.
    triggers: Vec<MessageId>,
    /// Last confirmed activity time.
    at: time::Instant,
    /// Sender whose last confirmed reply asked a clarification question.
    clarification_sender: Option<UserId>,
}

impl Branch {
    /// Builds an empty branch at `at`.
    const fn new(at: time::Instant) -> Self {
        Self {
            participants: Vec::new(),
            bot_messages: Vec::new(),
            triggers: Vec::new(),
            at,
            clarification_sender: None,
        }
    }

    /// Whether `participant` already belongs to this branch.
    fn contains_participant(&self, participant: Option<UserId>) -> bool {
        self.participants.contains(&participant)
    }

    /// Adds `participant` while preserving the bounded participant list.
    fn join(&mut self, participant: Option<UserId>) {
        if self.contains_participant(participant) {
            return;
        }
        if self.participants.len() >= MAX_BRANCH_PARTICIPANTS {
            let _dropped: Option<UserId> = self.participants.remove(0);
        }
        self.participants.push(participant);
    }

    /// Removes `participant` from this branch.
    fn leave(&mut self, participant: Option<UserId>) {
        self.participants.retain(|member| *member != participant);
        if self.clarification_sender == participant {
            self.clarification_sender = None;
        }
    }

    /// Whether this branch's last question awaited `sender`.
    fn awaits_clarification(&self, sender: Option<UserId>) -> bool {
        self.clarification_sender.is_some() && self.clarification_sender == sender
    }

    /// Remembers `id` in a bounded message-reference list.
    fn remember(list: &mut Vec<MessageId>, id: MessageId) {
        list.retain(|existing| *existing != id);
        if list.len() >= MAX_BRANCH_MESSAGES {
            let _dropped: MessageId = list.remove(0);
        }
        list.push(id);
    }

    /// Remembers a confirmed bot message.
    fn remember_bot_message(&mut self, id: MessageId) {
        Self::remember(&mut self.bot_messages, id);
    }

    /// Remembers an inbound trigger message.
    fn remember_trigger(&mut self, id: MessageId) {
        Self::remember(&mut self.triggers, id);
    }
}

/// Bound initiative reply history for one speaker in a scope.
#[derive(Clone, Debug)]
struct InitiativeReply {
    /// Confirmed bot messages in this initiative exchange.
    bot_messages: Vec<MessageId>,
    /// Last confirmed activity time.
    at: time::Instant,
}

/// Join queued by one message until its reply is confirmed.
#[derive(Clone, Copy, Debug)]
struct PendingJoin {
    /// Participant waiting for delivery confirmation.
    sender: Option<UserId>,
    /// Branch anchor this join will target.
    branch_anchor: MessageId,
    /// Bot message quoted by an explicit reply, when present.
    anchor: Option<MessageId>,
    /// Time this pending join was recorded.
    at: time::Instant,
}

/// Bounded attention entries partitioned by one branch scope.
#[derive(Default)]
struct ScopeState {
    /// Branches keyed by their anchor message.
    branches: HashMap<MessageId, Branch>,
    /// Initiative replies keyed by sender.
    initiative_replies: HashMap<Option<UserId>, InitiativeReply>,
    /// Pending joins keyed by exact inbound trigger message.
    pending_joins: HashMap<MessageId, PendingJoin>,
}

impl ScopeState {
    /// Whether this scope holds no state.
    fn is_empty(&self) -> bool {
        self.branches.is_empty()
            && self.initiative_replies.is_empty()
            && self.pending_joins.is_empty()
    }

    /// Finds the lowest-anchor branch matching `predicate` and counts all matches.
    fn matching_branches(&self, predicate: impl Fn(&Branch) -> bool) -> (Option<MessageId>, usize) {
        self.branches
            .iter()
            .filter(|&(_, branch)| predicate(branch))
            .fold((None, 0_usize), |(anchor, count), (candidate, _)| {
                let chosen = anchor
                    .filter(|current| current.0 <= candidate.0)
                    .unwrap_or(*candidate);
                (Some(chosen), count.saturating_add(1))
            })
    }

    /// Summarizes live branches against one sender.
    fn relation_summary(&self, sender: Option<UserId>) -> (bool, Option<MessageId>, usize, bool) {
        self.branches.iter().fold(
            (false, None, 0_usize, false),
            |(_, anchor, matches, has_known), (candidate, branch)| {
                let is_member = branch.contains_participant(sender);
                if is_member {
                    let matched_anchor = anchor
                        .filter(|current| current.0 <= candidate.0)
                        .unwrap_or(*candidate);
                    (
                        true,
                        Some(matched_anchor),
                        matches.saturating_add(1),
                        has_known,
                    )
                } else {
                    let known = has_known || branch.participants.iter().any(Option::is_some);
                    (true, anchor, matches, known)
                }
            },
        )
    }
}

/// Bounded branch, initiative, and addressed-stop state.
#[derive(Default)]
pub(crate) struct AttentionState {
    /// Per-scope partitions for branch and clarification state.
    scopes: HashMap<BranchScope, ScopeState>,
    /// Total retained branches across all scopes.
    branch_count: usize,
    /// Total pending joins across all scopes.
    pending_count: usize,
    /// Total initiative replies across all scopes.
    initiative_reply_count: usize,
    /// Personal stop records and chat-wide initiative cooldowns.
    timers: TimerState,
}

/// Parameters for one branch-relation classification query.
#[derive(Clone, Copy)]
pub(super) struct BranchQuery {
    /// Branch scope being inspected.
    scope: BranchScope,
    /// Inbound sender, when known.
    sender: Option<UserId>,
    /// Inbound message id being classified.
    message_id: MessageId,
    /// Clock instant used to expire stale state.
    now: time::Instant,
    /// Branch expiration window.
    window: Duration,
    /// Maximum retained branches across all scopes.
    limit: usize,
}

impl BranchQuery {
    /// Builds a branch query from runtime bounds.
    pub(super) const fn new(
        scope: BranchScope,
        sender: Option<UserId>,
        message_id: MessageId,
        now: time::Instant,
        window: Duration,
        limit: usize,
    ) -> Self {
        Self {
            scope,
            sender,
            message_id,
            now,
            window,
            limit,
        }
    }
}

impl AttentionState {
    /// Removes an empty scope partition.
    fn prune_scope(&mut self, scope: BranchScope) {
        if self.scopes.get(&scope).is_some_and(ScopeState::is_empty) {
            let _removed: Option<ScopeState> = self.scopes.remove(&scope);
        }
    }

    /// Removes and counts one branch.
    fn take_branch(&mut self, scope: BranchScope, anchor: MessageId) -> Option<Branch> {
        let removed = self
            .scopes
            .get_mut(&scope)
            .and_then(|state| state.branches.remove(&anchor));
        if removed.is_some() {
            self.branch_count = self.branch_count.saturating_sub(1);
            self.prune_scope(scope);
        }
        removed
    }

    /// Removes and counts one pending join.
    fn take_pending(&mut self, scope: BranchScope, trigger: MessageId) -> Option<PendingJoin> {
        let removed = self
            .scopes
            .get_mut(&scope)
            .and_then(|state| state.pending_joins.remove(&trigger));
        if removed.is_some() {
            self.pending_count = self.pending_count.saturating_sub(1);
            self.prune_scope(scope);
        }
        removed
    }

    /// Evicts the oldest branch across all scopes at capacity.
    fn evict_oldest_branch(&mut self) {
        let oldest = self
            .scopes
            .iter()
            .flat_map(|(scope, state)| {
                state
                    .branches
                    .iter()
                    .map(move |(anchor, branch)| ((*scope, *anchor), branch.at))
            })
            .min_by_key(|&((scope, anchor), at)| (at, scope, anchor.0))
            .map(|((scope, anchor), _)| (scope, anchor));
        if let Some((scope, anchor)) = oldest {
            let _removed: Option<Branch> = self.take_branch(scope, anchor);
        }
    }

    /// Evicts the oldest pending join across all scopes at capacity.
    fn evict_oldest_pending(&mut self) {
        let oldest = self
            .scopes
            .iter()
            .flat_map(|(scope, state)| {
                state
                    .pending_joins
                    .iter()
                    .map(move |(trigger, pending)| ((*scope, *trigger), pending.at))
            })
            .min_by_key(|&((scope, trigger), at)| (at, scope, trigger.0))
            .map(|((scope, trigger), _)| (scope, trigger));
        if let Some((scope, trigger)) = oldest {
            let _removed: Option<PendingJoin> = self.take_pending(scope, trigger);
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

    /// Expires branches in one scope.
    fn expire_branches(&mut self, scope: BranchScope, now: time::Instant, window: Duration) {
        let removed = if let Some(state) = self.scopes.get_mut(&scope) {
            let before = state.branches.len();
            state
                .branches
                .retain(|_, branch| now.saturating_duration_since(branch.at) < window);
            before.saturating_sub(state.branches.len())
        } else {
            0
        };
        self.branch_count = self.branch_count.saturating_sub(removed);
        self.prune_scope(scope);
    }

    /// Expires initiative replies in one scope.
    fn expire_initiative_replies(&mut self, scope: BranchScope, now: time::Instant) {
        let window = Duration::from_secs(CLARIFICATION_WINDOW_SECS);
        let removed = if let Some(state) = self.scopes.get_mut(&scope) {
            let before = state.initiative_replies.len();
            state
                .initiative_replies
                .retain(|_, entry| now.saturating_duration_since(entry.at) < window);
            before.saturating_sub(state.initiative_replies.len())
        } else {
            0
        };
        self.initiative_reply_count = self.initiative_reply_count.saturating_sub(removed);
        self.prune_scope(scope);
    }

    /// Expires all scoped entries for one scope.
    fn expire_scope(&mut self, scope: BranchScope, now: time::Instant, window: Duration) {
        let clarification = Duration::from_secs(CLARIFICATION_WINDOW_SECS);
        let Some((removed_branches, removed_pending, removed_initiative)) =
            self.scopes.get_mut(&scope).map(|state| {
                let branches_before = state.branches.len();
                state
                    .branches
                    .retain(|_, branch| now.saturating_duration_since(branch.at) < window);
                let pending_before = state.pending_joins.len();
                state
                    .pending_joins
                    .retain(|_, pending| now.saturating_duration_since(pending.at) < window);
                let initiative_before = state.initiative_replies.len();
                state
                    .initiative_replies
                    .retain(|_, entry| now.saturating_duration_since(entry.at) < clarification);
                (
                    branches_before.saturating_sub(state.branches.len()),
                    pending_before.saturating_sub(state.pending_joins.len()),
                    initiative_before.saturating_sub(state.initiative_replies.len()),
                )
            })
        else {
            return;
        };
        self.branch_count = self.branch_count.saturating_sub(removed_branches);
        self.pending_count = self.pending_count.saturating_sub(removed_pending);
        self.initiative_reply_count = self
            .initiative_reply_count
            .saturating_sub(removed_initiative);
        self.prune_scope(scope);
    }

    /// Stores a pending join for its exact inbound trigger.
    fn remember_pending(
        &mut self,
        scope: BranchScope,
        trigger: MessageId,
        pending: PendingJoin,
        limit: usize,
    ) {
        let exists = self
            .scopes
            .get(&scope)
            .is_some_and(|state| state.pending_joins.contains_key(&trigger));
        if exists {
            if let Some(state) = self.scopes.get_mut(&scope) {
                let _previous: Option<PendingJoin> = state.pending_joins.insert(trigger, pending);
            }
            return;
        }
        if self.pending_count >= limit {
            self.evict_oldest_pending();
        }
        let state = self.scopes.entry(scope).or_default();
        let _previous: Option<PendingJoin> = state.pending_joins.insert(trigger, pending);
        self.pending_count = self.pending_count.saturating_add(1);
    }

    /// Applies a confirmed reply to one branch.
    fn confirm_branch(
        &mut self,
        scope: BranchScope,
        anchor: MessageId,
        receipt: ReplyReceipt,
        remembered_anchor: Option<MessageId>,
        now: time::Instant,
        limit: usize,
    ) {
        let exists = self
            .scopes
            .get(&scope)
            .is_some_and(|state| state.branches.contains_key(&anchor));
        if !exists {
            if self.branch_count >= limit {
                self.evict_oldest_branch();
            }
            let state = self.scopes.entry(scope).or_default();
            let _previous: Option<Branch> = state.branches.insert(anchor, Branch::new(now));
            self.branch_count = self.branch_count.saturating_add(1);
        }
        if let Some(state) = self.scopes.get_mut(&scope)
            && let Some(branch) = state.branches.get_mut(&anchor)
        {
            branch.join(receipt.sender);
            if let Some(previous_anchor) = remembered_anchor {
                branch.remember_bot_message(previous_anchor);
            }
            branch.remember_bot_message(receipt.message_id);
            branch.remember_trigger(receipt.trigger_id);
            branch.at = now;
            branch.clarification_sender = if receipt.asked_question {
                receipt.sender
            } else {
                None
            };
        }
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
                Branch::remember(&mut entry.bot_messages, receipt.message_id);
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
            let _rejected: Option<PendingJoin> =
                self.take_pending(receipt.scope, receipt.trigger_id);
            return false;
        }
        self.expire_scope(receipt.scope, now, window);
        let pending_join = self.take_pending(receipt.scope, receipt.trigger_id);
        if receipt.initiative {
            self.record_initiative_reply(receipt, now, limit);
            return true;
        }
        if let Some(pending) = pending_join {
            let branch_anchor = if self
                .scopes
                .get(&receipt.scope)
                .is_some_and(|state| state.branches.contains_key(&pending.branch_anchor))
                || pending.branch_anchor == receipt.trigger_id
            {
                pending.branch_anchor
            } else {
                receipt.trigger_id
            };
            self.confirm_branch(
                receipt.scope,
                branch_anchor,
                receipt,
                pending.anchor,
                now,
                limit,
            );
            return true;
        }
        let (mut trigger_anchor, trigger_matches) = self
            .scopes
            .get(&receipt.scope)
            .map_or((None, 0_usize), |state| {
                state.matching_branches(|branch| branch.triggers.contains(&receipt.trigger_id))
            });
        if trigger_matches != 1 {
            trigger_anchor = None;
        }
        if trigger_anchor.is_none() && trigger_matches == 0 {
            let (member_anchor, member_matches) =
                self.scopes
                    .get(&receipt.scope)
                    .map_or((None, 0_usize), |state| {
                        state
                            .matching_branches(|branch| branch.contains_participant(receipt.sender))
                    });
            if member_matches == 1 {
                trigger_anchor = member_anchor;
            }
        }
        let branch_anchor = trigger_anchor.unwrap_or(receipt.trigger_id);
        self.confirm_branch(receipt.scope, branch_anchor, receipt, None, now, limit);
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

    /// Resolves one inbound message against branches in its scope.
    pub(super) fn branch_relation(
        &mut self,
        query: BranchQuery,
        explicit_bot_reply: Option<MessageId>,
    ) -> BranchRelation {
        if !query.scope.verifiable() {
            return BranchRelation::Inactive;
        }
        self.expire_scope(query.scope, query.now, query.window);
        if let Some(anchor) = explicit_bot_reply {
            return self.explicit_anchor_relation(query, anchor);
        }
        self.implicit_relation(query)
    }

    /// Resolves an explicit reply to a bot message anchor.
    fn explicit_anchor_relation(
        &mut self,
        query: BranchQuery,
        anchor: MessageId,
    ) -> BranchRelation {
        let scope = query.scope;
        let (matched_anchor, branch_matches) =
            self.scopes.get(&scope).map_or((None, 0_usize), |state| {
                state.matching_branches(|branch| branch.bot_messages.contains(&anchor))
            });
        if branch_matches > 1 {
            return BranchRelation::Ambiguous;
        }
        if let Some(branch_anchor) = matched_anchor {
            self.remember_pending(
                scope,
                query.message_id,
                PendingJoin {
                    sender: query.sender,
                    branch_anchor,
                    anchor: Some(anchor),
                    at: query.now,
                },
                query.limit,
            );
            let clarifying = self
                .scopes
                .get(&scope)
                .and_then(|state| state.branches.get(&branch_anchor))
                .is_some_and(|branch| branch.awaits_clarification(query.sender));
            return if clarifying {
                BranchRelation::SameClarification
            } else {
                BranchRelation::Same
            };
        }
        let initiative_matches = self.scopes.get(&scope).map_or(0_usize, |state| {
            state
                .initiative_replies
                .values()
                .filter(|entry| entry.bot_messages.contains(&anchor))
                .count()
        });
        if initiative_matches > 1 {
            return BranchRelation::Ambiguous;
        }
        let matched_initiative = initiative_matches == 1;
        self.remember_pending(
            scope,
            query.message_id,
            PendingJoin {
                sender: query.sender,
                branch_anchor: query.message_id,
                anchor: matched_initiative.then_some(anchor),
                at: query.now,
            },
            query.limit,
        );
        if matched_initiative {
            BranchRelation::Same
        } else {
            BranchRelation::Inactive
        }
    }

    /// Resolves an unanchored message against live branches in its scope.
    fn implicit_relation(&mut self, query: BranchQuery) -> BranchRelation {
        let scope = query.scope;
        let (any, member_anchor, member_matches, has_known_participant) = self
            .scopes
            .get(&scope)
            .map_or((false, None, 0_usize, false), |state| {
                state.relation_summary(query.sender)
            });
        if !any {
            return BranchRelation::Inactive;
        }
        if member_matches == 1 {
            if let Some(branch_anchor) = member_anchor {
                self.remember_pending(
                    scope,
                    query.message_id,
                    PendingJoin {
                        sender: query.sender,
                        branch_anchor,
                        anchor: None,
                        at: query.now,
                    },
                    query.limit,
                );
                let clarifying = self
                    .scopes
                    .get(&scope)
                    .and_then(|state| state.branches.get(&branch_anchor))
                    .is_some_and(|branch| branch.awaits_clarification(query.sender));
                if clarifying {
                    return BranchRelation::SameClarification;
                }
            }
            return BranchRelation::Same;
        }
        if member_matches > 1 {
            return BranchRelation::Ambiguous;
        }
        if has_known_participant {
            BranchRelation::Cross
        } else {
            BranchRelation::Other
        }
    }

    /// Whether one scope has any live branch.
    pub(super) fn followup_active(
        &mut self,
        scope: BranchScope,
        now: time::Instant,
        window: Duration,
    ) -> bool {
        if !scope.verifiable() {
            return false;
        }
        self.expire_branches(scope, now, window);
        self.scopes
            .get(&scope)
            .is_some_and(|state| !state.branches.is_empty())
    }

    /// Clears all branch and clarification state in one scope.
    pub(super) fn clear_scope_exchanges(&mut self, scope: BranchScope) {
        let Some(state) = self.scopes.remove(&scope) else {
            return;
        };
        self.branch_count = self.branch_count.saturating_sub(state.branches.len());
        self.pending_count = self.pending_count.saturating_sub(state.pending_joins.len());
        self.initiative_reply_count = self
            .initiative_reply_count
            .saturating_sub(state.initiative_replies.len());
    }

    /// Removes one speaker from all exchanges in one scope.
    pub(super) fn remove_speaker_exchange(&mut self, scope: BranchScope, speaker: Option<UserId>) {
        let Some((removed_branches, removed_pending, removed_initiative, empty)) =
            self.scopes.get_mut(&scope).map(|state| {
                let branches_before = state.branches.len();
                state.branches.retain(|_, branch| {
                    branch.leave(speaker);
                    !branch.participants.is_empty()
                });
                let removed_branches = branches_before.saturating_sub(state.branches.len());
                let initiative_before = state.initiative_replies.len();
                state
                    .initiative_replies
                    .retain(|participant, _| *participant != speaker);
                let removed_initiative =
                    initiative_before.saturating_sub(state.initiative_replies.len());
                let pending_before = state.pending_joins.len();
                let branches = &state.branches;
                state.pending_joins.retain(|_, pending| {
                    pending.sender != speaker && branches.contains_key(&pending.branch_anchor)
                });
                let removed_pending = pending_before.saturating_sub(state.pending_joins.len());
                (
                    removed_branches,
                    removed_pending,
                    removed_initiative,
                    state.is_empty(),
                )
            })
        else {
            return;
        };
        if empty {
            let _removed: Option<ScopeState> = self.scopes.remove(&scope);
        }
        self.branch_count = self.branch_count.saturating_sub(removed_branches);
        self.pending_count = self.pending_count.saturating_sub(removed_pending);
        self.initiative_reply_count = self
            .initiative_reply_count
            .saturating_sub(removed_initiative);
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
}
