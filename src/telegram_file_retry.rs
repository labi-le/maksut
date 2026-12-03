//! Failure classification for Bot API file downloads under `retry.telegram_file`.
//!
//! The `#[retryable]` attempt decides `Transient`/`Permanent` itself and the
//! driver only sees that decision. `chat_media` and `voice` download through the
//! same Bot API, so the policy handling lives here once.

use crate::retry::{AttemptFailure, RetryPolicy};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TelegramFileFault {
    Transient,
    Permanent,
}

/// The policy-relevant shape of a teloxide error, split from the concrete error
/// so the decision is testable without fabricating a `reqwest::Error`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TeloxideFault<'a> {
    Network,
    RetryAfter,
    ApiUnknown(&'a str),
    Other,
}

impl<'a> TeloxideFault<'a> {
    pub(crate) fn of(error: &'a teloxide::RequestError) -> Self {
        match error {
            teloxide::RequestError::Network(_) => Self::Network,
            teloxide::RequestError::RetryAfter(_) => Self::RetryAfter,
            teloxide::RequestError::Api(teloxide::ApiError::Unknown(description)) => {
                Self::ApiUnknown(description)
            }
            teloxide::RequestError::Api(_)
            | teloxide::RequestError::MigrateToChatId(_)
            | teloxide::RequestError::InvalidJson { .. }
            | teloxide::RequestError::Io(_) => Self::Other,
        }
    }
}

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

pub(crate) fn teloxide_fault(
    policy: &RetryPolicy,
    error: &teloxide::RequestError,
) -> TelegramFileFault {
    classify(policy, TeloxideFault::of(error))
}

pub(crate) fn http_status(policy: &RetryPolicy, status: u16) -> TelegramFileFault {
    if policy.retry_statuses.contains(&status) {
        TelegramFileFault::Transient
    } else {
        TelegramFileFault::Permanent
    }
}

pub(crate) fn transport(policy: &RetryPolicy) -> TelegramFileFault {
    if policy.retry_transport {
        TelegramFileFault::Transient
    } else {
        TelegramFileFault::Permanent
    }
}

pub(crate) fn timeout(policy: &RetryPolicy) -> AttemptFailure<TelegramFileFault> {
    if policy.retry_transport {
        AttemptFailure::retry(TelegramFileFault::Transient, "timeout")
    } else {
        AttemptFailure::stop(TelegramFileFault::Transient, "timeout")
    }
}
