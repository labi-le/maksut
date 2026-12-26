use crate::*;
use core::sync::atomic::{AtomicU64, Ordering};

/// Network retry policy. `attempts` counts the first try, so `1` disables
/// retries. Backoff grows as `base * 2^(n-1)`, capped at `max`.
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RetryPolicy {
    /// Total number of attempts, counting the first try.
    pub attempts: u32,
    /// Base backoff in milliseconds before the second attempt.
    pub base_backoff_ms: u64,
    /// Upper bound for a single backoff delay in milliseconds.
    pub max_backoff_ms: u64,
    /// HTTP status codes that make an attempt retryable.
    pub retry_statuses: Vec<u16>,
    /// Whether transport errors are retried.
    pub retry_transport: bool,
    /// Per-attempt window in milliseconds; `None` leaves the attempt uncapped.
    #[serde(default)]
    pub attempt_window_ms: Option<u64>,
}

#[expect(
    clippy::multiple_inherent_impl,
    reason = "the impl is split at this module boundary: construction lives here while validation lives in config_validate_extras"
)]
impl RetryPolicy {
    /// Backoff delay before the attempt that follows index `attempt`.
    pub(crate) fn delay(&self, attempt: u32) -> Duration {
        let factor = 1_u64 << attempt.min(16);
        let millis = self
            .base_backoff_ms
            .saturating_mul(factor)
            .min(self.max_backoff_ms);
        Duration::from_millis(millis)
    }

    /// Policy for LLM provider calls.
    pub(crate) fn llm() -> Self {
        Self {
            attempts: 5,
            base_backoff_ms: 400,
            max_backoff_ms: 2500,
            retry_statuses: vec![408, 429, 500, 502, 503, 504],
            retry_transport: true,
            attempt_window_ms: None,
        }
    }

    /// Policy for page fetches performed by the URL reader.
    pub(crate) fn read_url() -> Self {
        Self {
            attempts: 2,
            base_backoff_ms: 200,
            max_backoff_ms: 2000,
            retry_statuses: vec![408, 429, 500, 502, 503, 504],
            retry_transport: true,
            attempt_window_ms: None,
        }
    }

    /// Policy for search engine queries.
    pub(crate) fn search() -> Self {
        Self {
            attempts: 2,
            base_backoff_ms: 150,
            max_backoff_ms: 1000,
            retry_statuses: vec![429, 500, 502, 503, 504],
            retry_transport: true,
            attempt_window_ms: None,
        }
    }

    /// Policy for media downloads with a per-attempt window.
    pub(crate) const fn download() -> Self {
        Self {
            attempts: 2,
            base_backoff_ms: 1,
            max_backoff_ms: 1,
            retry_statuses: Vec::new(),
            retry_transport: true,
            attempt_window_ms: Some(45_000),
        }
    }

    /// Single-shot generic download used once the primary chain gives up.
    pub(crate) const fn download_fallback() -> Self {
        Self {
            attempts: 1,
            base_backoff_ms: 1,
            max_backoff_ms: 1,
            retry_statuses: Vec::new(),
            retry_transport: false,
            attempt_window_ms: None,
        }
    }

    /// Policy for outbound message delivery.
    pub(crate) fn delivery() -> Self {
        Self {
            attempts: 2,
            base_backoff_ms: 200,
            max_backoff_ms: 400,
            retry_statuses: vec![429],
            retry_transport: true,
            attempt_window_ms: None,
        }
    }

    /// Policy for Telegram file API calls.
    pub(crate) fn telegram_file() -> Self {
        Self {
            attempts: 2,
            base_backoff_ms: 150,
            max_backoff_ms: 300,
            retry_statuses: vec![408, 429, 500, 502, 503, 504],
            retry_transport: true,
            attempt_window_ms: None,
        }
    }

    /// Single-shot policy for selector completions.
    pub(crate) const fn selector() -> Self {
        Self {
            attempts: 1,
            base_backoff_ms: 1,
            max_backoff_ms: 1,
            retry_statuses: Vec::new(),
            retry_transport: false,
            attempt_window_ms: None,
        }
    }

    /// Single-shot policy for voice transcription uploads.
    pub(crate) const fn voice_stt() -> Self {
        Self {
            attempts: 1,
            base_backoff_ms: 1,
            max_backoff_ms: 1,
            retry_statuses: Vec::new(),
            retry_transport: false,
            attempt_window_ms: None,
        }
    }
}

/// `AtLeastOnce` operations are idempotent; `AtMostOnce` ones must not replay a
/// possibly-delivered request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Category {
    /// Idempotent operation; replaying an attempt is safe.
    AtLeastOnce,
    /// Operation must not replay a possibly-delivered request.
    AtMostOnce,
}

/// What the driver should do after a failed attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RetryDecision {
    /// Give up and surface the failure.
    Stop,
    /// Retry the operation and rebuild its state.
    Retry,
    /// Retry while keeping the state built so far.
    KeepState,
}

/// A failed attempt together with the driver's reaction to it.
#[derive(Clone, Debug)]
pub(crate) struct AttemptFailure<E> {
    /// The error surfaced if the plan gives up.
    pub error: E,
    /// Short static label describing where the attempt failed.
    pub detail: &'static str,
    /// Action the driver should take.
    pub decision: RetryDecision,
    /// Whether the failed request may have reached the remote side.
    pub ambiguous: bool,
    /// Server-provided wait before the next attempt.
    pub retry_after: Option<Duration>,
}

impl<E> AttemptFailure<E> {
    /// Build a failure that ends the plan immediately.
    pub(crate) const fn stop(error: E, detail: &'static str) -> Self {
        Self {
            error,
            detail,
            decision: RetryDecision::Stop,
            ambiguous: false,
            retry_after: None,
        }
    }

    /// Build a failure that retries with fresh state.
    pub(crate) const fn retry(error: E, detail: &'static str) -> Self {
        Self {
            error,
            detail,
            decision: RetryDecision::Retry,
            ambiguous: false,
            retry_after: None,
        }
    }

    /// Build a failure that retries while keeping the current state.
    pub(crate) const fn keep_state(error: E, detail: &'static str) -> Self {
        Self {
            error,
            detail,
            decision: RetryDecision::KeepState,
            ambiguous: false,
            retry_after: None,
        }
    }

    /// Mark the failed request as possibly delivered.
    pub(crate) const fn ambiguous(mut self) -> Self {
        self.ambiguous = true;
        self
    }

    /// Honour a server-provided wait before the next attempt.
    pub(crate) const fn after(mut self, wait: Duration) -> Self {
        self.retry_after = Some(wait);
        self
    }
}

/// What the driver hands to one attempt; `deadline` is capped by the plan window.
#[derive(Clone, Copy, Debug)]
pub(crate) struct AttemptCtx<'ctx> {
    /// Zero-based index of the attempt that is starting.
    pub attempt: u32,
    /// Hard deadline for this attempt, already capped by the plan window.
    pub deadline: time::Instant,
    /// Best-effort time excluded from the retry deadline across attempts.
    pub extension: &'ctx AtomicU64,
}

impl AttemptCtx<'_> {
    /// Extends the retry deadline so best-effort work does not spend budget.
    pub(crate) fn extend_deadline(&self, elapsed: Duration) {
        let nanos = u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX);
        let _: u64 = self.extension.fetch_add(nanos, Ordering::Relaxed);
    }
}

/// Deadline extended by recorded best-effort time.
fn effective_deadline(deadline: time::Instant, extension: &AtomicU64) -> time::Instant {
    let extra = Duration::from_nanos(extension.load(Ordering::Relaxed));
    deadline.checked_add(extra).unwrap_or(deadline)
}

/// The closed set of plans; the attribute name maps to exactly one policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Plan {
    /// LLM provider calls.
    Llm,
    /// Page fetches performed by the URL reader.
    ReadUrl,
    /// Search engine queries.
    Search,
    /// Media downloads bounded by a per-attempt window.
    Download,
    /// Single-shot generic download after the primary chain gives up.
    DownloadFallback,
    /// Outbound message delivery.
    Delivery,
    /// Telegram file API calls.
    TelegramFile,
    /// Selector completion calls.
    Selector,
    /// Voice transcription uploads; strictly single-shot.
    VoiceStt,
}

impl Plan {
    /// The configured policy for this plan.
    pub(crate) const fn settings(self, retry: &RetrySettings) -> &RetryPolicy {
        match self {
            Self::Llm => &retry.llm,
            Self::ReadUrl => &retry.read_url,
            Self::Search => &retry.search,
            Self::Download => &retry.download,
            Self::DownloadFallback => &retry.download_fallback,
            Self::Delivery => &retry.delivery,
            Self::TelegramFile => &retry.telegram_file,
            Self::Selector => &retry.selector,
            Self::VoiceStt => &retry.voice_stt,
        }
    }
}

/// Owns the attempt counter, backoff, shared deadline and category rule.
///
/// The attempt is never interrupted by the driver: only the operation knows
/// how to kill its own processes, stop its own body reader, or close its
/// socket. Best-effort time recorded through `AttemptCtx::extend_deadline`
/// is excluded from the retry budget across attempts.
///
/// # Errors
///
/// Returns the last [`AttemptFailure`] when the operation stops, the retry
/// budget is exhausted, or an `AtMostOnce` attempt is ambiguous.
pub(crate) async fn run_with_extension<'ctx, T, E, F, Fut>(
    plan: &RetryPolicy,
    category: Category,
    deadline: time::Instant,
    extension: &'ctx AtomicU64,
    mut attempt: F,
) -> Result<T, AttemptFailure<E>>
where
    F: FnMut(AttemptCtx<'ctx>) -> Fut,
    Fut: Future<Output = Result<T, AttemptFailure<E>>>,
{
    let mut attempt_index = 0_u32;
    let mut last_failure: Option<AttemptFailure<E>> = None;
    loop {
        let current_deadline = effective_deadline(deadline, extension);
        if attempt_index > 0
            && current_deadline
                .saturating_duration_since(time::Instant::now())
                .is_zero()
        {
            // Budget exhausted before the attempt: the operation must not start.
            if let Some(failure) = last_failure.take() {
                return Err(failure);
            }
        }
        let window = plan.attempt_window_ms.map(Duration::from_millis);
        let attempt_deadline = window.map_or(current_deadline, |window_length| {
            time::Instant::now()
                .checked_add(window_length)
                .map_or(current_deadline, |window_end| {
                    current_deadline.min(window_end)
                })
        });
        let ctx = AttemptCtx {
            attempt: attempt_index,
            deadline: attempt_deadline,
            extension,
        };
        let failure = match attempt(ctx).await {
            Ok(value) => return Ok(value),
            Err(failure) => failure,
        };
        let after_deadline = effective_deadline(deadline, extension);
        tracing::debug!(
            attempt = attempt_index.saturating_add(1),
            detail = failure.detail,
            decision = ?failure.decision,
            remaining_ms = u64::try_from(
                after_deadline.saturating_duration_since(time::Instant::now()).as_millis()
            ).unwrap_or(u64::MAX),
            "retry attempt failed"
        );
        let keep = failure.decision != RetryDecision::Stop;
        let ambiguous_at_most_once = category == Category::AtMostOnce && failure.ambiguous;
        if !keep || ambiguous_at_most_once {
            return Err(failure);
        }
        let left = after_deadline.saturating_duration_since(time::Instant::now());
        if attempt_index.saturating_add(1) >= plan.attempts || left.is_zero() {
            return Err(failure);
        }
        let wait = failure
            .retry_after
            .unwrap_or_else(|| plan.delay(attempt_index))
            .min(left);
        last_failure = Some(failure);
        time::sleep(wait).await;
        attempt_index = attempt_index.saturating_add(1);
    }
}
