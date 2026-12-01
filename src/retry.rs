use crate::*;
use std::future::Future;

/// Network retry policy. `attempts` counts the first try, so `1` disables
/// retries. Backoff grows as `base * 2^(n-1)`, capped at `max`.
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RetryPolicy {
    pub(crate) attempts: u32,
    pub(crate) base_backoff_ms: u64,
    pub(crate) max_backoff_ms: u64,
    pub(crate) retry_statuses: Vec<u16>,
    pub(crate) retry_transport: bool,
    #[serde(default)]
    pub(crate) attempt_window_ms: Option<u64>,
}

impl RetryPolicy {
    /// `attempt` is the zero-based index of the try that just failed.
    pub(crate) fn should_retry(&self, attempt: u32) -> bool {
        attempt.saturating_add(1) < self.attempts
    }

    pub(crate) fn retry_status(&self, status: u16) -> bool {
        self.retry_statuses.contains(&status)
    }

    /// Sleeps the exponential backoff without crossing `deadline`. Returns
    /// false when the budget is exhausted, so the caller stops retrying.
    pub(crate) async fn backoff(&self, attempt: u32, deadline: time::Instant) -> bool {
        let left = deadline.saturating_duration_since(time::Instant::now());
        if left.is_zero() {
            tracing::debug!(
                attempt = attempt + 1,
                remaining_ms = 0,
                "retry budget exhausted"
            );
            return false;
        }
        let delay = self.delay(attempt).min(left);
        tracing::debug!(
            attempt = attempt + 1,
            delay_ms = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX),
            remaining_ms = u64::try_from(left.as_millis()).unwrap_or(u64::MAX),
            "retry backoff"
        );
        time::sleep(delay).await;
        true
    }

    pub(crate) fn delay(&self, attempt: u32) -> Duration {
        let factor = 1u64 << attempt.min(16);
        let millis = self
            .base_backoff_ms
            .saturating_mul(factor)
            .min(self.max_backoff_ms);
        Duration::from_millis(millis)
    }
}

impl RetryPolicy {
    pub(crate) fn llm() -> Self {
        Self {
            attempts: 3,
            base_backoff_ms: 400,
            max_backoff_ms: 2500,
            retry_statuses: vec![408, 429, 500, 502, 503, 504],
            retry_transport: true,
            attempt_window_ms: None,
        }
    }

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

    pub(crate) fn download() -> Self {
        Self {
            attempts: 2,
            base_backoff_ms: 1,
            max_backoff_ms: 1,
            retry_statuses: vec![],
            retry_transport: false,
            attempt_window_ms: Some(45_000),
        }
    }

    pub(crate) fn download_fallback() -> Self {
        Self {
            attempts: 1,
            base_backoff_ms: 1,
            max_backoff_ms: 1,
            retry_statuses: vec![],
            retry_transport: false,
            attempt_window_ms: None,
        }
    }

    pub(crate) fn delivery() -> Self {
        Self {
            attempts: 2,
            base_backoff_ms: 200,
            max_backoff_ms: 400,
            retry_statuses: vec![],
            retry_transport: false,
            attempt_window_ms: None,
        }
    }

    pub(crate) fn telegram_file() -> Self {
        Self {
            attempts: 2,
            base_backoff_ms: 150,
            max_backoff_ms: 300,
            retry_statuses: vec![],
            retry_transport: false,
            attempt_window_ms: None,
        }
    }
}

/// `AtLeastOnce` operations are idempotent; `AtMostOnce` ones must not replay a
/// possibly-delivered request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Category {
    AtLeastOnce,
    AtMostOnce,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RetryDecision {
    Stop,
    Retry,
    KeepState,
}

#[derive(Clone, Debug)]
pub(crate) struct AttemptFailure<E> {
    pub(crate) error: E,
    pub(crate) detail: &'static str,
    pub(crate) decision: RetryDecision,
    pub(crate) ambiguous: bool,
    pub(crate) retry_after: Option<Duration>,
}

impl<E> AttemptFailure<E> {
    pub(crate) fn stop(error: E, detail: &'static str) -> Self {
        Self {
            error,
            detail,
            decision: RetryDecision::Stop,
            ambiguous: false,
            retry_after: None,
        }
    }

    pub(crate) fn retry(error: E, detail: &'static str) -> Self {
        Self {
            error,
            detail,
            decision: RetryDecision::Retry,
            ambiguous: false,
            retry_after: None,
        }
    }

    pub(crate) fn keep_state(error: E, detail: &'static str) -> Self {
        Self {
            error,
            detail,
            decision: RetryDecision::KeepState,
            ambiguous: false,
            retry_after: None,
        }
    }

    pub(crate) fn ambiguous(mut self) -> Self {
        self.ambiguous = true;
        self
    }

    pub(crate) fn after(mut self, wait: Duration) -> Self {
        self.retry_after = Some(wait);
        self
    }
}

/// What the driver hands to one attempt. `restart` is true when the previous
/// attempt's state was thrown away; `deadline` is capped by the plan window.
#[derive(Clone, Copy, Debug)]
pub(crate) struct AttemptCtx {
    pub(crate) attempt: u32,
    pub(crate) restart: bool,
    pub(crate) deadline: time::Instant,
}

/// The closed set of plans; the attribute name maps to exactly one policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Plan {
    Llm,
    ReadUrl,
    Search,
    Download,
    DownloadFallback,
    Delivery,
    TelegramFile,
}

impl Plan {
    pub(crate) fn settings(self, retry: &RetrySettings) -> &RetryPolicy {
        match self {
            Plan::Llm => &retry.llm,
            Plan::ReadUrl => &retry.read_url,
            Plan::Search => &retry.search,
            Plan::Download => &retry.download,
            Plan::DownloadFallback => &retry.download_fallback,
            Plan::Delivery => &retry.delivery,
            Plan::TelegramFile => &retry.telegram_file,
        }
    }
}

/// Owns the attempt counter, backoff, shared deadline and category rule. The
/// attempt is never interrupted by the driver: only the operation knows how
/// to kill its own processes, stop its own body reader, or close its socket.
pub(crate) async fn run<T, E, F, Fut>(
    plan: &RetryPolicy,
    category: Category,
    deadline: time::Instant,
    mut attempt: F,
) -> Result<T, AttemptFailure<E>>
where
    F: FnMut(AttemptCtx) -> Fut,
    Fut: Future<Output = Result<T, AttemptFailure<E>>>,
{
    let mut restart = false;
    let mut attempt_index = 0u32;
    let mut last_failure: Option<AttemptFailure<E>> = None;
    loop {
        if attempt_index > 0
            && deadline
                .saturating_duration_since(time::Instant::now())
                .is_zero()
        {
            // Budget exhausted before the attempt: the operation must not start.
            if let Some(failure) = last_failure.take() {
                return Err(failure);
            }
        }
        let window = plan.attempt_window_ms.map(Duration::from_millis);
        let attempt_deadline = window
            .map(|w| deadline.min(time::Instant::now() + w))
            .unwrap_or(deadline);
        let ctx = AttemptCtx {
            attempt: attempt_index,
            restart,
            deadline: attempt_deadline,
        };
        let failure = match attempt(ctx).await {
            Ok(value) => return Ok(value),
            Err(failure) => failure,
        };
        tracing::debug!(
            attempt = attempt_index + 1,
            detail = failure.detail,
            decision = ?failure.decision,
            remaining_ms = u64::try_from(
                deadline.saturating_duration_since(time::Instant::now()).as_millis()
            ).unwrap_or(u64::MAX),
            "retry attempt failed"
        );
        let keep = failure.decision != RetryDecision::Stop;
        let ambiguous_at_most_once = category == Category::AtMostOnce && failure.ambiguous;
        if !keep || ambiguous_at_most_once {
            return Err(failure);
        }
        let left = deadline.saturating_duration_since(time::Instant::now());
        if attempt_index + 1 >= plan.attempts || left.is_zero() {
            return Err(failure);
        }
        let wait = failure
            .retry_after
            .unwrap_or_else(|| plan.delay(attempt_index))
            .min(left);
        restart = failure.decision != RetryDecision::KeepState;
        last_failure = Some(failure);
        time::sleep(wait).await;
        attempt_index += 1;
    }
}
