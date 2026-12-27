use crate::ChatConfig;
use crate::prelude::{ChatId, Duration, HashMap, UserId, config, time};

/// Minimum interval between two unsolicited group interventions.
const INITIATIVE_WINDOW_SECS: u64 = 180;
/// How long an addressed stop suppresses its speaker's initiative.
const STOP_SUPPRESSION_SECS: u64 = 60;
/// How long after a stop one directed request may resume the exchange.
const STOP_RESUME_SECS: u64 = 180;

/// Last bot activity in one chat and the user who spoke to it.
#[derive(Clone, Copy)]
struct ActiveFollowup {
    /// Time of the latest bot reply.
    at: time::Instant,
    /// Speaker whose turn owns the window.
    speaker: Option<UserId>,
}

/// Bounded per-chat followup, initiative, and addressed-stop state.
#[derive(Default)]
pub(crate) struct AttentionState {
    /// Active follow-up windows keyed by chat.
    followups: HashMap<ChatId, ActiveFollowup>,
    /// Last unsolicited intervention keyed by chat.
    initiatives: HashMap<ChatId, time::Instant>,
    /// Addressed stops keyed by chat and speaker.
    stops: HashMap<(ChatId, Option<UserId>), time::Instant>,
}

/// What the router may do with an unaddressed message right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AttentionStatus {
    /// The sender is still inside a 60-second stop suppression.
    pub stop_suppressed: bool,
    /// A clear directed request may resume after the stop suppression.
    pub stop_resume_available: bool,
    /// The group's unsolicited-intervention slot is still cooling down.
    pub initiative_cooling: bool,
}

/// Refreshes the follow-up window unless an addressed stop arrived after `since`.
pub(crate) async fn note_reply_after(
    chat: &ChatConfig,
    chat_id: ChatId,
    user_id: Option<UserId>,
    since: Option<time::Instant>,
) -> bool {
    let now = time::Instant::now();
    let window = Duration::from_secs(config().chat.followup_window_secs);
    let limit = config().chat.max_active_chats;
    let mut state = chat.attention.lock().await;
    if let (Some(stop_since), Some(user)) = (since, user_id)
        && state
            .stops
            .get(&(chat_id, Some(user)))
            .is_some_and(|at| *at >= stop_since)
    {
        return false;
    }
    if state.followups.len() >= limit && !state.followups.contains_key(&chat_id) {
        state
            .followups
            .retain(|_, entry| now.saturating_duration_since(entry.at) < window);
        if state.followups.len() >= limit
            && let Some(oldest) = state
                .followups
                .iter()
                .min_by_key(|(_, entry)| entry.at)
                .map(|(key, _)| *key)
        {
            let _: Option<ActiveFollowup> = state.followups.remove(&oldest);
        }
    }
    let _: Option<ActiveFollowup> = state.followups.insert(
        chat_id,
        ActiveFollowup {
            at: now,
            speaker: user_id,
        },
    );
    true
}

/// Forgets the follow-up window for `chat_id`.
pub(crate) async fn clear_followup(chat: &ChatConfig, chat_id: ChatId) {
    let mut state = chat.attention.lock().await;
    let _: Option<ActiveFollowup> = state.followups.remove(&chat_id);
}

/// Forgets `chat_id`'s follow-up window only when it belongs to `speaker`.
pub(crate) async fn clear_followup_for(
    chat: &ChatConfig,
    chat_id: ChatId,
    speaker: Option<UserId>,
) {
    let mut state = chat.attention.lock().await;
    if state
        .followups
        .get(&chat_id)
        .is_some_and(|entry| entry.speaker == speaker)
    {
        let _: Option<ActiveFollowup> = state.followups.remove(&chat_id);
    }
}

/// Whether a reply in `chat_id` would still count as a follow-up.
pub(crate) async fn followup_active(chat: &ChatConfig, chat_id: ChatId) -> bool {
    followup_speaker(chat, chat_id).await.is_some()
}

/// The speaker a live follow-up window belongs to, dropping the entry once it expires.
pub(crate) async fn followup_speaker(chat: &ChatConfig, chat_id: ChatId) -> Option<Option<UserId>> {
    let now = time::Instant::now();
    let window = Duration::from_secs(config().chat.followup_window_secs);
    let mut state = chat.attention.lock().await;
    match state.followups.get(&chat_id).copied() {
        Some(entry) if now.saturating_duration_since(entry.at) < window => Some(entry.speaker),
        Some(_) => {
            let _: Option<ActiveFollowup> = state.followups.remove(&chat_id);
            None
        }
        None => None,
    }
}

/// Records an addressed stop and clears only that speaker's exchange.
pub(crate) async fn record_stop_at(
    chat: &ChatConfig,
    chat_id: ChatId,
    sender: Option<UserId>,
    now: time::Instant,
) {
    let limit = config().chat.max_active_chats;
    let resume = Duration::from_secs(STOP_RESUME_SECS);
    let mut state = chat.attention.lock().await;
    if let Some(user) = sender {
        if state.stops.len() >= limit && !state.stops.contains_key(&(chat_id, Some(user))) {
            state
                .stops
                .retain(|_, at| now.saturating_duration_since(*at) < resume);
            if state.stops.len() >= limit
                && let Some(oldest) = state
                    .stops
                    .iter()
                    .min_by_key(|(_, at)| **at)
                    .map(|(key, _)| *key)
            {
                let _: Option<time::Instant> = state.stops.remove(&oldest);
            }
        }
        let _: Option<time::Instant> = state.stops.insert((chat_id, Some(user)), now);
    }
    if sender.is_none()
        || state
            .followups
            .get(&chat_id)
            .is_some_and(|entry| entry.speaker == sender)
    {
        let _: Option<ActiveFollowup> = state.followups.remove(&chat_id);
    }
}

/// Drops a stop entry old enough that a concurrent stop is preserved.
pub(crate) async fn clear_stop_before(
    chat: &ChatConfig,
    chat_id: ChatId,
    sender: Option<UserId>,
    before: time::Instant,
) {
    let Some(user) = sender else {
        return;
    };
    let mut state = chat.attention.lock().await;
    if state
        .stops
        .get(&(chat_id, Some(user)))
        .is_some_and(|at| *at <= before)
    {
        let _: Option<time::Instant> = state.stops.remove(&(chat_id, Some(user)));
    }
}

/// Reads the stop and initiative timers without mutating them.
pub(crate) async fn attention_status(
    chat: &ChatConfig,
    chat_id: ChatId,
    sender: Option<UserId>,
    now: time::Instant,
) -> AttentionStatus {
    let stop_suppression = Duration::from_secs(STOP_SUPPRESSION_SECS);
    let resume = Duration::from_secs(STOP_RESUME_SECS);
    let initiative_window = Duration::from_secs(INITIATIVE_WINDOW_SECS);
    let state = chat.attention.lock().await;
    let elapsed_stop = sender
        .and_then(|user| state.stops.get(&(chat_id, Some(user))).copied())
        .map(|at| now.saturating_duration_since(at));
    AttentionStatus {
        stop_suppressed: elapsed_stop.is_some_and(|elapsed| elapsed < stop_suppression),
        stop_resume_available: elapsed_stop
            .is_some_and(|elapsed| elapsed >= stop_suppression && elapsed < resume),
        initiative_cooling: state
            .initiatives
            .get(&chat_id)
            .is_some_and(|at| now.saturating_duration_since(*at) < initiative_window),
    }
}

/// Atomically claims the group's unsolicited-intervention slot.
pub(crate) async fn claim_initiative_at(
    chat: &ChatConfig,
    chat_id: ChatId,
    sender: Option<UserId>,
    now: time::Instant,
) -> bool {
    let stop_suppression = Duration::from_secs(STOP_SUPPRESSION_SECS);
    let initiative_window = Duration::from_secs(INITIATIVE_WINDOW_SECS);
    let limit = config().chat.max_active_chats;
    let mut state = chat.attention.lock().await;
    if let Some(user) = sender
        && state
            .stops
            .get(&(chat_id, Some(user)))
            .is_some_and(|at| now.saturating_duration_since(*at) < stop_suppression)
    {
        return false;
    }
    if state
        .initiatives
        .get(&chat_id)
        .is_some_and(|at| now.saturating_duration_since(*at) < initiative_window)
    {
        return false;
    }
    if state.initiatives.len() >= limit && !state.initiatives.contains_key(&chat_id) {
        state
            .initiatives
            .retain(|_, at| now.saturating_duration_since(*at) < initiative_window);
        if state.initiatives.len() >= limit
            && let Some(oldest) = state
                .initiatives
                .iter()
                .min_by_key(|(_, at)| **at)
                .map(|(key, _)| *key)
        {
            let _: Option<time::Instant> = state.initiatives.remove(&oldest);
        }
    }
    let _: Option<time::Instant> = state.initiatives.insert(chat_id, now);
    true
}
