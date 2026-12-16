use crate::bounded_fetch::{ClientSource, fetch_until, fetch_until_with};
use crate::fetch_error::{FetchCategory, FetchError};
use crate::prelude::*;
use crate::retry::{AttemptFailure, Category, RetryPolicy, run_with_extension};
use crate::test_support::{mock_server_with_headers, mock_server_with_statuses};
use core::cell::Cell;
use core::sync::atomic::AtomicU64;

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
/// Panics when the retry ignores the server's `Retry-After` and comes back
/// after the ordinary backoff.
#[tokio::test]
async fn fetch_until_waits_for_retry_after_before_the_next_attempt() {
    let server = mock_server_with_headers(vec![
        (429, vec![("Retry-After", "1")], b"{}".to_vec()),
        (200, Vec::new(), b"ok".to_vec()),
    ])
    .await;
    let address = server.url.socket_addrs(|| None).unwrap()[0];
    let client = reqwest::Client::builder()
        .resolve("retry-after.example", address)
        .build()
        .unwrap();
    let url = Url::parse("http://retry-after.example/").unwrap();
    let started = time::Instant::now();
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
    assert!(
        started.elapsed() >= Duration::from_millis(900),
        "the retry came back after {:?}, before the 1 s Retry-After",
        started.elapsed()
    );
    assert_eq!(server.requests.lock().unwrap().len(), 2);
    server.task.abort();
}

/// # Panics
///
/// Panics when a host that asked for a 30 s wait is dialled again inside the
/// same turn instead of being skipped.
#[tokio::test]
async fn a_host_that_asked_to_wait_is_skipped_until_retry_after() {
    let server =
        mock_server_with_headers(vec![(429, vec![("Retry-After", "30")], b"{}".to_vec())]).await;
    let address = server.url.socket_addrs(|| None).unwrap()[0];
    let client = reqwest::Client::builder()
        .resolve("cooldown.example", address)
        .build()
        .unwrap();
    let deadline = time::Instant::now() + Duration::from_secs(2);
    let first = fetch_until_with(
        Url::parse("http://cooldown.example/first").unwrap(),
        "*/*",
        None,
        1024,
        deadline,
        ClientSource::Fixed(&client),
    )
    .await
    .err()
    .expect("a 30 s Retry-After cannot fit the 2 s deadline");
    assert_eq!(first.status, Some(429));
    let second = fetch_until_with(
        Url::parse("http://cooldown.example/second").unwrap(),
        "*/*",
        None,
        1024,
        time::Instant::now() + Duration::from_secs(2),
        ClientSource::Fixed(&client),
    )
    .await
    .err()
    .expect("the host is still cooling down");
    assert_eq!(second.status, Some(429));
    let remaining = second
        .retry_after
        .expect("the cooldown rejection must carry the remaining wait");
    assert!(remaining > Duration::ZERO);
    assert!(remaining <= Duration::from_secs(30));
    assert_eq!(
        server.requests.lock().unwrap().len(),
        1,
        "the cooling host must not be dialled again"
    );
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
    let extension = AtomicU64::new(0);
    let result: Result<u8, _> = run_with_extension(
        &policy,
        Category::AtLeastOnce,
        deadline,
        &extension,
        |_ctx| {
            calls.set(calls.get() + 1);
            let error = error(FetchCategory::Http, Some(429));
            async move { Err(AttemptFailure::retry(error, "fetch retry")) }
        },
    )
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
    let extension = AtomicU64::new(0);
    let result: Result<u8, _> = run_with_extension(
        &policy,
        Category::AtLeastOnce,
        deadline,
        &extension,
        |_ctx| {
            calls.set(calls.get() + 1);
            let error = error(FetchCategory::Http, Some(404));
            async move { Err(AttemptFailure::stop(error, "fetch failed")) }
        },
    )
    .await;
    assert_eq!(result.expect_err("404 must fail").error.status, Some(404));
    assert_eq!(calls.get(), 1);
}
