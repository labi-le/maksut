//! Personal stop timers and chat-wide initiative cooldowns.

use super::AttentionStatus;
use crate::prelude::{ChatId, Duration, HashMap, UserId, time};
use core::hash::Hash;

/// How long a chat-wide initiative claim cools down.
const INITIATIVE_WINDOW_SECS: u64 = 180;
/// How long an addressed stop suppresses its speaker.
const STOP_SUPPRESSION_SECS: u64 = 60;
/// How long after a stop a directed request may resume the exchange.
const STOP_RESUME_SECS: u64 = 180;

/// Personal stop state with a retained stale-completion barrier.
#[derive(Clone, Copy, Debug)]
struct Suppression {
    /// Time of the stop.
    at: time::Instant,
    /// Whether explicit re-entry cleared suppression while keeping the barrier.
    cleared: bool,
}

/// Bounded personal stop records and chat-wide initiative cooldowns.
#[derive(Default)]
pub(super) struct TimerState {
    /// Chat-wide initiative cooldown timestamps.
    initiatives: HashMap<ChatId, time::Instant>,
    /// Personal stop records keyed by chat and speaker.
    stops: HashMap<(ChatId, Option<UserId>), Suppression>,
}

/// Removes the oldest entry when `map` is at capacity.
fn evict_oldest<K, V>(map: &mut HashMap<K, V>, limit: usize, at: impl Fn(&V) -> time::Instant)
where
    K: Copy + Eq + Hash + Ord,
{
    if map.len() >= limit
        && let Some(oldest) = map
            .iter()
            .min_by_key(|&(key, value)| (at(value), *key))
            .map(|(key, _)| *key)
    {
        let _removed: Option<V> = map.remove(&oldest);
    }
}

impl TimerState {
    /// Records one active stop, applying the bounded map capacity.
    pub(super) fn record_stop(
        &mut self,
        chat_id: ChatId,
        user: UserId,
        now: time::Instant,
        limit: usize,
    ) {
        let key = (chat_id, Some(user));
        if !self.stops.contains_key(&key) && self.stops.len() >= limit {
            self.prune_stops(now);
            evict_oldest(&mut self.stops, limit, |stop| stop.at);
        }
        let _previous: Option<Suppression> = self.stops.insert(
            key,
            Suppression {
                at: now,
                cleared: false,
            },
        );
    }

    /// Marks an old stop cleared while retaining its completion barrier.
    pub(super) fn clear_stop_before(
        &mut self,
        chat_id: ChatId,
        sender: Option<UserId>,
        before: time::Instant,
    ) {
        let Some(user) = sender else {
            return;
        };
        if let Some(stop) = self.stops.get_mut(&(chat_id, Some(user)))
            && stop.at <= before
        {
            stop.cleared = true;
        }
    }

    /// Whether the speaker has a recorded stop at or after `since`.
    pub(super) fn has_stop_at_or_after(
        &self,
        chat_id: ChatId,
        user: UserId,
        since: time::Instant,
    ) -> bool {
        self.stops
            .get(&(chat_id, Some(user)))
            .is_some_and(|stop| stop.at >= since)
    }

    /// Reads the stop and initiative timers without mutating them.
    pub(super) fn attention_status(
        &self,
        chat_id: ChatId,
        sender: Option<UserId>,
        now: time::Instant,
    ) -> AttentionStatus {
        let stop_suppression = Duration::from_secs(STOP_SUPPRESSION_SECS);
        let resume = Duration::from_secs(STOP_RESUME_SECS);
        let initiative_window = Duration::from_secs(INITIATIVE_WINDOW_SECS);
        let elapsed_stop = self.active_stop_elapsed(chat_id, sender, now);
        AttentionStatus {
            stop_suppressed: elapsed_stop.is_some_and(|elapsed| elapsed < stop_suppression),
            stop_resume_available: elapsed_stop
                .is_some_and(|elapsed| elapsed >= stop_suppression && elapsed < resume),
            initiative_cooling: self
                .initiative_at(chat_id)
                .is_some_and(|at| now.saturating_duration_since(at) < initiative_window),
        }
    }

    /// Atomically claims the chat's initiative slot when not stopped or cooling.
    pub(super) fn claim_initiative(
        &mut self,
        chat_id: ChatId,
        sender: Option<UserId>,
        now: time::Instant,
        limit: usize,
    ) -> bool {
        let stop_suppression = Duration::from_secs(STOP_SUPPRESSION_SECS);
        let initiative_window = Duration::from_secs(INITIATIVE_WINDOW_SECS);
        if self
            .active_stop_elapsed(chat_id, sender, now)
            .is_some_and(|elapsed| elapsed < stop_suppression)
        {
            return false;
        }
        if self
            .initiative_at(chat_id)
            .is_some_and(|at| now.saturating_duration_since(at) < initiative_window)
        {
            return false;
        }
        self.record_initiative_claim(chat_id, now, limit, initiative_window);
        true
    }

    /// Removes inactive entries from the bounded stop map.
    fn prune_stops(&mut self, now: time::Instant) {
        let resume = Duration::from_secs(STOP_RESUME_SECS);
        self.stops
            .retain(|_, stop| !stop.cleared && now.saturating_duration_since(stop.at) < resume);
    }

    /// Elapsed time since the sender's active uncleared stop.
    fn active_stop_elapsed(
        &self,
        chat_id: ChatId,
        sender: Option<UserId>,
        now: time::Instant,
    ) -> Option<Duration> {
        sender
            .and_then(|user| self.stops.get(&(chat_id, Some(user))).copied())
            .filter(|stop| !stop.cleared)
            .map(|stop| now.saturating_duration_since(stop.at))
    }

    /// Reads the chat-wide initiative cooldown timestamp.
    fn initiative_at(&self, chat_id: ChatId) -> Option<time::Instant> {
        self.initiatives.get(&chat_id).copied()
    }

    /// Records one initiative claim, applying the bounded map capacity.
    fn record_initiative_claim(
        &mut self,
        chat_id: ChatId,
        now: time::Instant,
        limit: usize,
        window: Duration,
    ) {
        if self.initiatives.len() >= limit && !self.initiatives.contains_key(&chat_id) {
            self.initiatives
                .retain(|_, at| now.saturating_duration_since(*at) < window);
            evict_oldest(&mut self.initiatives, limit, |at| *at);
        }
        let _previous: Option<time::Instant> = self.initiatives.insert(chat_id, now);
    }
}
