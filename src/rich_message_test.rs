use crate::retry::{RetryDecision, RetryPolicy};
use crate::rich_message::{
    DeliveryFault, delivery_action, delivery_failure_with, permanent_chat_error,
};
use core::time::Duration;
use teloxide::types::{ChatId, Seconds};

fn policy(retry_transport: bool, retry_statuses: Vec<u16>) -> RetryPolicy {
    RetryPolicy {
        attempts: 2,
        base_backoff_ms: 200,
        max_backoff_ms: 400,
        retry_statuses,
        retry_transport,
        attempt_window_ms: None,
    }
}

/// Transport faults retry only when the policy allows transport retries.
///
/// # Panics
///
/// Panics when a delivery decision differs from the expected tuple.
#[test]
fn transport_retries_follow_the_transport_flag() {
    assert_eq!(
        delivery_action(DeliveryFault::Network, &policy(true, vec![429])),
        (RetryDecision::Retry, false, None)
    );
    assert_eq!(
        delivery_action(DeliveryFault::Network, &policy(false, vec![429])),
        (RetryDecision::Stop, false, None)
    );
}

/// Only a rate limit listed in the policy is retried with a wait.
///
/// # Panics
///
/// Panics when a delivery decision differs from the expected tuple.
#[test]
fn only_the_definitive_rate_limit_follows_the_status_list() {
    let wait = Duration::from_secs(2);
    assert_eq!(
        delivery_action(DeliveryFault::RateLimited(wait), &policy(false, vec![429])),
        (RetryDecision::Retry, false, Some(wait))
    );
    assert_eq!(
        delivery_action(DeliveryFault::RateLimited(wait), &policy(true, vec![])),
        (RetryDecision::Stop, false, None)
    );
}

/// Timeouts and server errors stop without a replay.
///
/// # Panics
///
/// Panics when a delivery decision differs from the expected tuple.
#[test]
fn timeouts_and_server_errors_stay_ambiguous_stops() {
    for fault in [DeliveryFault::Timeout, DeliveryFault::ServerError] {
        assert_eq!(
            delivery_action(fault, &policy(true, vec![408, 429, 500, 502, 503, 504])),
            (RetryDecision::Stop, true, None),
            "{fault:?} must never be replayed"
        );
    }
    assert_eq!(
        delivery_action(DeliveryFault::Rejected, &policy(true, vec![429])),
        (RetryDecision::Stop, false, None)
    );
}

/// A server error stays ambiguous and stopped.
///
/// # Panics
///
/// Panics when the failure's decision, ambiguity, or wait differs.
#[test]
fn delivery_failure_keeps_server_errors_ambiguous_and_stopped() {
    let error = teloxide::RequestError::Api(teloxide::ApiError::Unknown(
        "Internal Server Error 502".into(),
    ));
    let failure = delivery_failure_with(&policy(true, vec![429, 500, 502]), error);
    assert_eq!(failure.decision, RetryDecision::Stop);
    assert!(failure.ambiguous);
    assert_eq!(failure.retry_after, None);
}

/// The rate-limit wait is carried only when 429 is listed.
///
/// # Panics
///
/// Panics when the failure's decision or wait differs.
#[test]
fn delivery_failure_carries_the_rate_limit_wait_only_when_429_is_listed() {
    let error = teloxide::RequestError::RetryAfter(Seconds::from_seconds(30));
    let failure = delivery_failure_with(&policy(true, vec![429]), error);
    assert_eq!(failure.decision, RetryDecision::Retry);
    assert!(!failure.ambiguous);
    assert_eq!(failure.retry_after, Some(Duration::from_secs(5)));

    let retry_after_error = teloxide::RequestError::RetryAfter(Seconds::from_seconds(30));
    let retry_after_failure = delivery_failure_with(&policy(true, vec![]), retry_after_error);
    assert_eq!(retry_after_failure.decision, RetryDecision::Stop);
    assert_eq!(retry_after_failure.retry_after, None);
}

/// Rejections stop without ambiguity.
///
/// # Panics
///
/// Panics when the failure's decision or ambiguity differs.
#[test]
fn delivery_rejections_stop_without_ambiguity() {
    let error = teloxide::RequestError::Api(teloxide::ApiError::Unknown("Bad Request".into()));
    let failure = delivery_failure_with(&policy(true, vec![429]), error);
    assert_eq!(failure.decision, RetryDecision::Stop);
    assert!(!failure.ambiguous);
}

/// # Panics
///
/// Panics when media-only permission errors are treated as chat loss.
#[test]
fn permanent_chat_error_ignores_media_specific_rights() {
    for description in [
        "Bad Request: chat not found",
        "Forbidden: bot was blocked by the user",
        "Bad Request: CHAT_WRITE_FORBIDDEN",
        "Bad Request: not enough rights to send messages to the chat",
        "Bad Request: have no rights to send a message",
        "Forbidden: user is deactivated",
        "Forbidden: bot can't initiate conversation with a user",
        "Bad Request: need administrator rights in the channel chat",
        "Forbidden: bot is not a member of the group chat",
        "Forbidden: bot is not a member of the channel chat",
        "Bad Request: group chat was deactivated",
    ] {
        let error = teloxide::RequestError::Api(teloxide::ApiError::Unknown(description.into()));
        assert!(permanent_chat_error(&error), "{description}");
    }
    assert!(permanent_chat_error(
        &teloxide::RequestError::MigrateToChatId(ChatId(123))
    ));
    for api in [
        teloxide::ApiError::GroupDeactivated,
        teloxide::ApiError::NotEnoughRightsToPostMessages,
        teloxide::ApiError::UserDeactivated,
        teloxide::ApiError::CantInitiateConversation,
        teloxide::ApiError::CantTalkWithBots,
    ] {
        let debug = format!("{api:?}");
        assert!(
            permanent_chat_error(&teloxide::RequestError::Api(api)),
            "{debug}"
        );
    }
    for description in [
        "Bad Request: not enough rights to send photos to the chat",
        "Bad Request: not enough rights to send documents to the chat",
        "Bad Request: have no rights to send media messages to the chat",
        "Bad Request: message text is empty",
    ] {
        let error = teloxide::RequestError::Api(teloxide::ApiError::Unknown(description.into()));
        assert!(!permanent_chat_error(&error), "{description}");
    }
}
