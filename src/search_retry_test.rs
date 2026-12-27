use crate::chat_stub::TurnProgress;
use crate::prelude::*;
use crate::retry::{AttemptFailure, Category, RetryPolicy, run_with_extension};
use crate::search::{SearchClient, SearchFailure, SearchHit, SearchProvider};
use crate::test_support::*;
use crate::tool_progress::{ProgressDelay, run_before_deadline};
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Mutex;
use tokio::net::TcpListener;

fn client(url: &Url) -> SearchClient {
    SearchClient {
        url: url.clone(),
        provider: SearchProvider::Tavily,
        tavily_key: None,
        http: reqwest::Client::new(),
        engine_cooldowns: Arc::new(Mutex::new(HashMap::new())),
    }
}

/// # Panics
///
/// Panics when the stalled progress edit consumes the auto-search deadline.
#[tokio::test]
async fn slow_progress_edit_does_not_consume_the_auto_search_deadline() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let api_url = Url::parse(&format!("http://{address}/")).unwrap();
    let bot = Bot::new("123:features-token-one").set_api_url(api_url);
    let stalled = tokio::spawn(async move {
        let mut held = Vec::new();
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            held.push(stream);
        }
        drop(held);
    });
    let progress = TurnProgress::new(bot, ChatId(-920_020), MessageId(90), None);
    let delay = ProgressDelay::default();
    let deadline = time::Instant::now()
        .checked_add(Duration::from_millis(100))
        .unwrap();
    let completed = run_before_deadline(
        deadline,
        &delay,
        Some((Some(&progress), "🔎 Пробую Firecrawl")),
        async { 7_u8 },
    )
    .await;
    stalled.abort();
    assert_eq!(completed.ok(), Some(7));
    assert!(
        delay.spent() >= Duration::from_secs(2),
        "{:?}",
        delay.spent()
    );
}

/// Runs the Tavily search path against a mock server.
///
/// # Errors
///
/// Returns the search failure when the provider rejects the request.
async fn tavily(url: &Url) -> Result<Vec<SearchHit>, SearchFailure> {
    client(url)
        .tavily_search(url, "key", "query", 5, None)
        .await
}

/// # Panics
///
/// Panics when the retried request does not return the expected hit count.
#[tokio::test]
async fn transient_status_is_retried() {
    let server = mock_server_with_statuses(vec![
        (429, "{}".into()),
        (
            200,
            r#"{"results":[{"title":"a","url":"https://example.com/","content":"b"}]}"#.into(),
        ),
    ])
    .await;
    let hits = tavily(&server.url).await.unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(server.requests.lock().unwrap().len(), 2);
    server.task.abort();
}

/// # Panics
///
/// Panics when the rejected request is retried or the error is missing.
#[tokio::test]
async fn rejected_status_is_not_retried() {
    let server = mock_server_with_statuses(vec![(404, "{}".into())]).await;
    let _error: SearchFailure = tavily(&server.url).await.unwrap_err();
    assert_eq!(server.requests.lock().unwrap().len(), 1);
    server.task.abort();
}

/// # Panics
///
/// Panics when the exhausted engine is not cooled down or is retried.
#[tokio::test]
async fn an_exhausted_429_cools_the_engine_down() {
    let server = mock_server_with_statuses(vec![(429, "{}".into()), (429, "{}".into())]).await;
    let client = client(&server.url);
    let _error: SearchFailure = client
        .tavily_search(&server.url, "key", "query", 5, None)
        .await
        .unwrap_err();
    assert!(
        client.is_engine_cooled_down(SearchProvider::Tavily),
        "the exhausted 429 must set the engine cooldown"
    );
    assert_eq!(server.requests.lock().unwrap().len(), 2);
    server.task.abort();
}

/// Counts transport connection attempts under `retry_transport`.
///
/// # Panics
///
/// Panics when the listener cannot bind or the mock URL is invalid.
async fn count_transport_attempts(retry_transport: bool) -> u32 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let accepted = Arc::new(AtomicU32::new(0));
    let counter = Arc::clone(&accepted);
    let task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let _count: u32 = counter.fetch_add(1, Ordering::SeqCst);
            drop(stream);
        }
    });
    let url = Url::parse(&format!("http://{address}/")).unwrap();
    let http = reqwest::Client::new();
    let policy = RetryPolicy {
        attempts: 2,
        base_backoff_ms: 1,
        max_backoff_ms: 1,
        retry_statuses: vec![],
        retry_transport,
        attempt_window_ms: None,
    };
    let now = time::Instant::now();
    let deadline = now.checked_add(Duration::from_secs(5)).unwrap_or(now);
    let extension = AtomicU64::new(0);
    let result: Result<(), AttemptFailure<SearchFailure>> = run_with_extension(
        &policy,
        Category::AtLeastOnce,
        deadline,
        &extension,
        |_ctx| {
            let request = http.get(url.clone());
            async move {
                match request.send().await {
                    Ok(_) => Ok(()),
                    Err(error) => {
                        let failure = if error.is_timeout() {
                            SearchFailure::Timeout
                        } else {
                            SearchFailure::Unavailable
                        };
                        if retry_transport {
                            Err(AttemptFailure::retry(failure, "transport"))
                        } else {
                            Err(AttemptFailure::stop(failure, "transport"))
                        }
                    }
                }
            }
        },
    )
    .await;
    assert!(result.is_err());
    let attempts = accepted.load(Ordering::SeqCst);
    task.abort();
    attempts
}

/// # Panics
///
/// Panics when the transport failure is not retried through `search_once`.
#[tokio::test]
async fn transport_failure_through_search_once_is_retried() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let accepted = Arc::new(AtomicU32::new(0));
    let counter = Arc::clone(&accepted);
    let task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let _count: u32 = counter.fetch_add(1, Ordering::SeqCst);
            drop(stream);
        }
    });
    let url = Url::parse(&format!("http://{address}/")).unwrap();
    let _error: SearchFailure = tavily(&url).await.unwrap_err();
    assert_eq!(accepted.load(Ordering::SeqCst), 2);
    task.abort();
}

/// # Panics
///
/// Panics when a non-retryable transport failure runs more than once.
#[tokio::test]
async fn transport_failure_without_retry_runs_once() {
    assert_eq!(count_transport_attempts(false).await, 1);
}

/// # Panics
///
/// Panics when a retryable transport failure does not run twice.
#[tokio::test]
async fn transport_failure_with_retry_runs_twice() {
    assert_eq!(count_transport_attempts(true).await, 2);
}
