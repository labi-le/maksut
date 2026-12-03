use crate::retry::{RetryDecision, RetryPolicy};
use crate::rich_message::{DeliveryFault, delivery_action, delivery_failure_with};
use core::time::Duration;
use teloxide::types::Seconds;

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

#[test]
fn delivery_rejections_stop_without_ambiguity() {
    let error = teloxide::RequestError::Api(teloxide::ApiError::Unknown("Bad Request".into()));
    let failure = delivery_failure_with(&policy(true, vec![429]), error);
    assert_eq!(failure.decision, RetryDecision::Stop);
    assert!(!failure.ambiguous);
}
