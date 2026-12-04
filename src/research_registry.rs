use crate::chat_text::truncate_text;
use crate::prelude::*;
use tokio::sync::watch::error::SendError;
use tokio::sync::{Mutex, watch};

/// Upper bound on the rows `research_status` returns in one call, so the tool
/// payload stays bounded even for the owner's `all_chats` view.
const SNAPSHOT_ROWS: usize = 20;
/// Question text is user input echoed back to the model; the snapshot keeps a
/// readable prefix instead of the whole 500-character question.
const QUESTION_CHARS: usize = 200;

/// State the model sees for a pass; `Canceled` and `TimedOut` are distinct so
/// the reply can say who stopped it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ResearchStatus {
    /// Still collecting sources and still cancellable.
    Running,
    /// Finished within the query and time budget.
    Completed,
    /// Stopped through `research_cancel`.
    Canceled,
    /// Hit the pass deadline.
    TimedOut,
}

impl ResearchStatus {
    /// Stable label used in JSON payloads and reply text.
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Canceled => "canceled",
            Self::TimedOut => "timed_out",
        }
    }

    /// Whether the pass can still make progress.
    const fn is_running(self) -> bool {
        matches!(self, Self::Running)
    }
}

/// Row the registry hands to `research_status`; `elapsed_ms` stays `u128`
/// here and is clamped only when serialized.
#[derive(Debug)]
pub(crate) struct ResearchSnapshot {
    /// Registry-unique id (`res-N`).
    pub id: String,
    /// Telegram user that started the pass.
    pub user_id: UserId,
    /// Question echo, already truncated for the payload.
    pub question: String,
    /// Current pass state.
    pub status: ResearchStatus,
    /// Queries already answered.
    pub completed_queries: usize,
    /// Queries planned for this pass.
    pub total_queries: usize,
    /// Sources collected so far.
    pub sources: usize,
    /// Wall-clock time since the pass started.
    pub elapsed_ms: u128,
}

impl ResearchSnapshot {
    /// Tool-facing row; `elapsed_ms` is clamped to `u64` so the JSON number
    /// stays portable. Consumes the snapshot because the only caller drops it.
    pub(crate) fn into_json(self) -> Value {
        serde_json::json!({
            "id": self.id,
            "user_id": self.user_id.0,
            "question": self.question,
            "status": self.status.name(),
            "completed_queries": self.completed_queries,
            "total_queries": self.total_queries,
            "sources": self.sources,
            "elapsed_ms": u64::try_from(self.elapsed_ms).unwrap_or(u64::MAX),
        })
    }
}

/// One tracked pass; the cancellation channel is created here and handed to
/// the running job.
struct Entry {
    /// Registry-unique id.
    id: String,
    /// Chat that owns the pass; non-owners only see their own chat.
    chat_id: ChatId,
    /// Telegram user that started the pass.
    user_id: UserId,
    /// Full question text as the model sent it.
    question: String,
    /// When the pass was registered.
    started_at: time::Instant,
    /// Set once the pass reaches a terminal state; the TTL sweep keys on it.
    finished_at: Option<time::Instant>,
    /// Queries planned for this pass.
    total_queries: usize,
    /// Queries already answered.
    completed_queries: usize,
    /// Sources collected so far.
    sources: usize,
    /// Current pass state.
    status: ResearchStatus,
    /// Sending `true` asks the running pass to stop.
    cancel: watch::Sender<bool>,
}

impl Entry {
    /// Copies the entry into a payload row, clamping the question on the way.
    fn snapshot(&self, now: time::Instant) -> ResearchSnapshot {
        let end = self.finished_at.unwrap_or(now);
        ResearchSnapshot {
            id: self.id.clone(),
            user_id: self.user_id,
            question: truncate_text(&self.question, QUESTION_CHARS),
            status: self.status,
            completed_queries: self.completed_queries,
            total_queries: self.total_queries,
            sources: self.sources,
            elapsed_ms: end.duration_since(self.started_at).as_millis(),
        }
    }
}

/// Mutable registry state behind one async mutex.
struct Inner {
    /// Monotonic counter behind pass ids.
    next_seq: u64,
    /// Hard cap on tracked rows; finished ones are evicted first.
    max_entries: usize,
    /// Finished entries older than this are swept.
    ttl: Duration,
    /// All tracked passes in start order.
    entries: Vec<Entry>,
}

impl Inner {
    /// Finished entries older than the TTL are dropped; running entries are
    /// never expired because their owner still holds the join handle.
    fn evict(&mut self, now: time::Instant) {
        let ttl = self.ttl;
        self.entries.retain(|entry| {
            entry
                .finished_at
                .is_none_or(|finished| now.duration_since(finished) <= ttl)
        });
    }
}

/// Tracks running and recently finished research passes.
///
/// The model inspects them with `research_status` and aborts one with
/// `research_cancel`. The registry is the only shared state between concurrent
/// turns of one chat; the pass itself stays synchronous inside its own tool
/// round.
pub(crate) struct ResearchRegistry {
    /// Shared state; every method locks it.
    inner: Mutex<Inner>,
}

/// Handle for one running pass.
///
/// Every path through `collect_research` calls `finish`; a dropped handle
/// (whole turn aborted) leaves the entry `running` until the process restarts,
/// because the TTL sweep only expires finished entries.
pub(crate) struct ResearchJob<'job> {
    /// Registry the pass was registered in.
    registry: &'job ResearchRegistry,
    /// Id assigned at registration.
    id: String,
    /// Receives `true` when someone cancels the pass.
    cancel: watch::Receiver<bool>,
}

/// Filters one `research_status` listing.
pub(crate) struct SnapshotFilter<'filter> {
    /// Chat the caller is acting in.
    pub chat_id: ChatId,
    /// Owner-only: list every chat instead of just `chat_id`.
    pub all_chats: bool,
    /// Whether the caller is the bot owner.
    pub owner: bool,
    /// Exact pass id the caller asked for.
    pub research_id: Option<&'filter str>,
}

/// One `research_cancel` request.
pub(crate) struct CancelRequest<'request> {
    /// Chat the caller is acting in.
    pub chat_id: ChatId,
    /// Telegram user issuing the cancel.
    pub user_id: UserId,
    /// Whether the caller is the bot owner.
    pub owner: bool,
    /// Exact pass id the caller asked for.
    pub research_id: Option<&'request str>,
}

impl ResearchRegistry {
    /// Builds the registry from the `research` config section.
    pub(crate) fn from_config() -> Self {
        let research = &config().research;
        Self::new(
            research.max_tracked,
            Duration::from_secs(research.tracked_ttl_secs),
        )
    }

    /// Creates an empty registry with the given cap and TTL.
    pub(crate) fn new(max_entries: usize, ttl: Duration) -> Self {
        Self {
            inner: Mutex::new(Inner {
                next_seq: 0,
                max_entries: max_entries.max(1),
                ttl,
                entries: Vec::new(),
            }),
        }
    }

    /// Registers a new pass and returns the handle that reports its progress.
    ///
    /// # Errors
    ///
    /// Returns an error when every tracked slot is held by a running pass.
    pub(crate) async fn start(
        &self,
        chat_id: ChatId,
        user_id: UserId,
        question: &str,
        total_queries: usize,
    ) -> Result<ResearchJob<'_>, String> {
        let now = time::Instant::now();
        let mut inner = self.inner.lock().await;
        inner.evict(now);
        while inner.entries.len() >= inner.max_entries {
            let Some(oldest) = inner
                .entries
                .iter()
                .position(|entry| entry.finished_at.is_some())
            else {
                return Err("слишком много активных ресерчей".into());
            };
            let _removed: Entry = inner.entries.remove(oldest);
        }
        inner.next_seq = inner.next_seq.saturating_add(1);
        let id = format!("res-{}", inner.next_seq);
        let (cancel, receiver) = watch::channel(false);
        inner.entries.push(Entry {
            id: id.clone(),
            chat_id,
            user_id,
            question: question.to_owned(),
            started_at: now,
            finished_at: None,
            total_queries,
            completed_queries: 0,
            sources: 0,
            status: ResearchStatus::Running,
            cancel,
        });
        drop(inner);
        Ok(ResearchJob {
            registry: self,
            id,
            cancel: receiver,
        })
    }

    /// Rows matching the filter, newest first, plus whether more were cut off.
    pub(crate) async fn snapshots(
        &self,
        filter: SnapshotFilter<'_>,
    ) -> (Vec<ResearchSnapshot>, bool) {
        let now = time::Instant::now();
        let mut inner = self.inner.lock().await;
        inner.evict(now);
        let mut rows = Vec::new();
        let mut truncated = false;
        // The owner addressing one explicit id crosses chats, exactly like
        // `cancel`; an unfiltered listing still needs `all_chats`.
        let any_chat = filter.all_chats || (filter.owner && filter.research_id.is_some());
        for entry in inner.entries.iter().rev() {
            if !any_chat && entry.chat_id != filter.chat_id {
                continue;
            }
            if filter.research_id.is_some_and(|wanted| wanted != entry.id) {
                continue;
            }
            if rows.len() == SNAPSHOT_ROWS {
                truncated = true;
                break;
            }
            rows.push(entry.snapshot(now));
        }
        drop(inner);
        (rows, truncated)
    }

    /// Cancels one pass.
    ///
    /// A participant may cancel only a pass they started; the bot owner may
    /// cancel any pass they can see.
    ///
    /// # Errors
    ///
    /// Returns an error when the id does not resolve, the pass belongs to
    /// someone else, or it already reached a terminal state.
    pub(crate) async fn cancel(
        &self,
        request: CancelRequest<'_>,
    ) -> Result<ResearchSnapshot, String> {
        let now = time::Instant::now();
        let mut inner = self.inner.lock().await;
        inner.evict(now);
        // Without an id the caller targets their own running pass; the owner
        // targets the newest one in the chat.
        let index = request.research_id.map_or_else(
            || {
                inner.entries.iter().rposition(|entry| {
                    entry.status.is_running()
                        && entry.chat_id == request.chat_id
                        && (request.owner || entry.user_id == request.user_id)
                })
            },
            |id| {
                inner.entries.iter().position(|entry| {
                    entry.id == id && (request.owner || entry.chat_id == request.chat_id)
                })
            },
        );
        let Some(entry) = index.and_then(|position| inner.entries.get_mut(position)) else {
            return Err(request.research_id.map_or_else(
                || "нет активного ресерча".into(),
                |id| format!("ресерч {id} не найден"),
            ));
        };
        if !request.owner && entry.user_id != request.user_id {
            return Err("чужой ресерч отменить нельзя".into());
        }
        if !entry.status.is_running() {
            return Err(format!(
                "ресерч {} уже завершён: {}",
                entry.id,
                entry.status.name()
            ));
        }
        entry.status = ResearchStatus::Canceled;
        entry.finished_at = Some(now);
        // A closed receiver means the pass already returned; the terminal
        // status it recorded stands and the signal is simply unobserved.
        let _cancel: Result<(), SendError<bool>> = entry.cancel.send(true);
        let snapshot = entry.snapshot(now);
        drop(inner);
        Ok(snapshot)
    }
}

impl ResearchJob<'_> {
    /// Id assigned at registration.
    pub(crate) fn id(&self) -> &str {
        &self.id
    }

    /// Separate receiver for `select!`: borrowing the job itself there would
    /// conflict with the progress update in the other branch.
    pub(crate) fn receiver(&self) -> watch::Receiver<bool> {
        self.cancel.clone()
    }

    /// Updates the live counters between query rounds.
    pub(crate) async fn progress(&self, completed_queries: usize, sources: usize) {
        let mut inner = self.registry.inner.lock().await;
        if let Some(entry) = inner
            .entries
            .iter_mut()
            .find(|entry| entry.id == self.id && entry.status.is_running())
        {
            entry.completed_queries = completed_queries;
            entry.sources = sources;
        }
    }

    /// Records the terminal state unless `research_cancel` already did. The
    /// pass' own count wins over the value it wrote before the cancel signal.
    pub(crate) async fn finish(
        self,
        status: ResearchStatus,
        completed_queries: usize,
        sources: usize,
    ) {
        let now = time::Instant::now();
        let mut inner = self.registry.inner.lock().await;
        if let Some(entry) = inner.entries.iter_mut().find(|entry| entry.id == self.id) {
            entry.completed_queries = completed_queries;
            entry.sources = sources;
            if entry.status.is_running() {
                entry.status = status;
                entry.finished_at = Some(now);
            }
        }
    }
}
