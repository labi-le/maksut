use crate::fetch_error::{FetchCategory, FetchError, retryable};
use crate::prelude::*;
use crate::retry::RetryPolicy;

fn error(category: FetchCategory, status: Option<u16>) -> FetchError {
    FetchError {
        category,
        status,
        host: None,
        path: None,
        message: String::new(),
        retry_after: None,
    }
}

/// # Panics
///
/// Panics when the conversion does not keep exactly the user text.
#[test]
fn display_and_string_conversion_carry_only_the_user_text() {
    let failure = FetchError {
        category: FetchCategory::Http,
        status: Some(503),
        host: Some("example.com".into()),
        path: Some("/feed".into()),
        message: "хост ответил HTTP 503".into(),
        retry_after: None,
    };
    assert_eq!(failure.to_string(), "хост ответил HTTP 503");
    assert_eq!(failure.user_reason(), failure.to_string());
    let text: String = failure.into();
    assert_eq!(text, "хост ответил HTTP 503");
}

/// # Panics
///
/// Panics when the stored host or path is wrong or the query leaks.
#[test]
fn locating_an_error_keeps_host_and_path_but_drops_the_query() {
    let url = Url::parse("https://example.com/search?q=term&token=bar").unwrap();
    let failure = FetchError::new(FetchCategory::Http, "хост ответил HTTP 500").at(&url);
    assert_eq!(failure.host.as_deref(), Some("example.com"));
    assert_eq!(failure.path.as_deref(), Some("/search"));
    assert!(!failure.to_string().contains("term"));
    assert!(!failure.path.unwrap_or_default().contains('?'));
}

/// # Panics
///
/// Panics when a status or category retries against the policy.
#[test]
fn retry_matches_policy_statuses_and_the_transport_flag() {
    let policy = RetryPolicy {
        attempts: 3,
        base_backoff_ms: 1,
        max_backoff_ms: 1,
        retry_statuses: vec![429, 500],
        retry_transport: true,
        attempt_window_ms: None,
    };
    for status in [429, 500] {
        assert!(
            retryable(&policy, &error(FetchCategory::Http, Some(status))),
            "listed status {status} must retry"
        );
    }
    for status in [404, 503] {
        assert!(
            !retryable(&policy, &error(FetchCategory::Http, Some(status))),
            "unlisted status {status} must not retry"
        );
    }
    assert!(!retryable(&policy, &error(FetchCategory::Http, None)));
    assert!(retryable(&policy, &error(FetchCategory::Transport, None)));
    let no_transport_retry = RetryPolicy {
        retry_transport: false,
        ..policy.clone()
    };
    assert!(!retryable(
        &no_transport_retry,
        &error(FetchCategory::Transport, None)
    ));
    for category in [
        FetchCategory::Timeout,
        FetchCategory::TooLarge,
        FetchCategory::Redirect,
        FetchCategory::InvalidUrl,
    ] {
        assert!(
            !retryable(&policy, &error(category, None)),
            "{category:?} must never retry"
        );
    }
}
