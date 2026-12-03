use crate::bounded_fetch::{
    ClientSource, FetchCategory, FetchError, fetch_until, fetch_until_with, retryable,
};
use crate::prelude::*;
use crate::retry::{AttemptFailure, Category, RetryPolicy, run};
use crate::test_support::mock_server_with_statuses;
use core::cell::Cell;

fn error(category: FetchCategory, status: Option<u16>) -> FetchError {
    FetchError {
        category,
        status,
        host: None,
        path: None,
        message: String::new(),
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

/// # Panics
///
/// Panics when the expired deadline does not fail as a timeout.
#[tokio::test]
async fn an_exhausted_deadline_fails_before_touching_the_network() {
    let url = Url::parse("https://example.com/search?q=term").unwrap();
    let failure = fetch_until(url, "*/*", None, 1024, time::Instant::now())
        .await
        .err()
        .expect("expired deadline must fail");
    assert_eq!(failure.category, FetchCategory::Timeout);
    assert_eq!(failure.user_reason(), "таймаут");
    assert_eq!(failure.host.as_deref(), Some("example.com"));
    assert_eq!(failure.path.as_deref(), Some("/search"));
    assert_eq!(failure.status, None);
}

fn retry_policy() -> RetryPolicy {
    RetryPolicy {
        attempts: 2,
        base_backoff_ms: 1,
        max_backoff_ms: 1,
        retry_statuses: vec![429],
        retry_transport: false,
        attempt_window_ms: None,
    }
}

/// # Panics
///
/// Panics when the retried request does not return the second status.
#[tokio::test]
async fn fetch_until_retries_a_429_then_succeeds() {
    let server = mock_server_with_statuses(vec![(429, "{}".into()), (200, "ok".into())]).await;
    let address = server.url.socket_addrs(|| None).unwrap()[0];
    let client = reqwest::Client::builder()
        .resolve("example.com", address)
        .build()
        .unwrap();
    let url = Url::parse("http://example.com/").unwrap();
    let fetched = fetch_until_with(
        url,
        "*/*",
        None,
        1024,
        time::Instant::now() + Duration::from_secs(5),
        ClientSource::Fixed(&client),
    )
    .await
    .unwrap();
    assert_eq!(fetched.body, b"ok");
    assert_eq!(server.requests.lock().unwrap().len(), 2);
    server.task.abort();
}

/// # Panics
///
/// Panics when the policy allows fewer or more than two attempts.
#[tokio::test]
async fn fetch_stops_after_the_policy_budget() {
    let calls = Cell::new(0_u32);
    let deadline = time::Instant::now() + Duration::from_secs(1);
    let policy = retry_policy();
    let result: Result<u8, _> = run(&policy, Category::AtLeastOnce, deadline, |_ctx| {
        calls.set(calls.get() + 1);
        let error = error(FetchCategory::Http, Some(429));
        async move { Err(AttemptFailure::retry(error, "fetch retry")) }
    })
    .await;
    assert_eq!(
        result.expect_err("both attempts must fail").error.status,
        Some(429)
    );
    assert_eq!(calls.get(), 2);
}

/// # Panics
///
/// Panics when a 404 is retried or surfaces another status.
#[tokio::test]
async fn fetch_does_not_retry_a_404() {
    let calls = Cell::new(0_u32);
    let deadline = time::Instant::now() + Duration::from_secs(1);
    let policy = retry_policy();
    let result: Result<u8, _> = run(&policy, Category::AtLeastOnce, deadline, |_ctx| {
        calls.set(calls.get() + 1);
        let error = error(FetchCategory::Http, Some(404));
        async move { Err(AttemptFailure::stop(error, "fetch failed")) }
    })
    .await;
    assert_eq!(result.expect_err("404 must fail").error.status, Some(404));
    assert_eq!(calls.get(), 1);
}
