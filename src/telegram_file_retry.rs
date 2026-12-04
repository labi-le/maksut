//! Failure classification for Bot API file downloads under `retry.telegram_file`.
//!
//! The `#[retryable]` attempt decides `Transient`/`Permanent` itself and the
//! driver only sees that decision. `chat_media` and `voice` download through the
//! same Bot API, so the policy handling lives here once.

use crate::retry::{AttemptFailure, RetryPolicy};

/// Policy decision for a failed Bot API file download.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TelegramFileFault {
    /// The policy allows another attempt.
    Transient,
    /// The policy forbids another attempt.
    Permanent,
}

/// The policy-relevant shape of a teloxide error, split from the concrete error
/// so the decision is testable without fabricating a `reqwest::Error`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TeloxideFault<'error> {
    /// Transport failure, governed by `retry_transport`.
    Network,
    /// Telegram asked to wait, governed by status 429.
    RetryAfter,
    /// API error whose description may carry a retry status code.
    ApiUnknown(&'error str),
    /// Any other error, never retried.
    Other,
}

impl<'error> TeloxideFault<'error> {
    /// Classifies `error` without keeping the concrete error type.
    pub(crate) fn of(error: &'error teloxide::RequestError) -> Self {
        match error {
            teloxide::RequestError::Network(_) => Self::Network,
            teloxide::RequestError::RetryAfter(_) => Self::RetryAfter,
            teloxide::RequestError::Api(teloxide::ApiError::Unknown(description)) => {
                Self::ApiUnknown(description)
            }
            teloxide::RequestError::Api(_)
            | teloxide::RequestError::MigrateToChatId(_)
            | teloxide::RequestError::InvalidJson { source: _, raw: _ }
            | teloxide::RequestError::Io(_) => Self::Other,
        }
    }
}

/// Applies `policy` to a classified fault.
pub(crate) fn classify(policy: &RetryPolicy, fault: TeloxideFault<'_>) -> TelegramFileFault {
    let transient = match fault {
        TeloxideFault::Network => policy.retry_transport,
        TeloxideFault::RetryAfter => policy.retry_statuses.contains(&429),
        TeloxideFault::ApiUnknown(description) => policy.retry_statuses.iter().any(|status| {
            let code = status.to_string();
            description.contains(code.as_str())
        }),
        TeloxideFault::Other => false,
    };
    if transient {
        TelegramFileFault::Transient
    } else {
        TelegramFileFault::Permanent
    }
}

/// Convenience wrapper that classifies the error and applies the policy.
pub(crate) fn teloxide_fault(
    policy: &RetryPolicy,
    error: &teloxide::RequestError,
) -> TelegramFileFault {
    classify(policy, TeloxideFault::of(error))
}

/// Decision for an HTTP status returned by the Bot API.
pub(crate) fn http_status(policy: &RetryPolicy, status: u16) -> TelegramFileFault {
    if policy.retry_statuses.contains(&status) {
        TelegramFileFault::Transient
    } else {
        TelegramFileFault::Permanent
    }
}

/// Decision for a transport-level failure.
pub(crate) const fn transport(policy: &RetryPolicy) -> TelegramFileFault {
    if policy.retry_transport {
        TelegramFileFault::Transient
    } else {
        TelegramFileFault::Permanent
    }
}

/// Decision for a request that exceeded its deadline.
pub(crate) const fn timeout(policy: &RetryPolicy) -> AttemptFailure<TelegramFileFault> {
    if policy.retry_transport {
        AttemptFailure::retry(TelegramFileFault::Transient, "timeout")
    } else {
        AttemptFailure::stop(TelegramFileFault::Transient, "timeout")
    }
}
