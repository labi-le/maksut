use crate::prelude::*;
use crate::retry::{AttemptFailure, Category, RetryPolicy};
use crate::search::{SearchClient, SearchFailure, SearchProvider};
use crate::test_support::*;
use std::sync::atomic::{AtomicU32, Ordering};

fn client(url: &Url) -> SearchClient {
    SearchClient {
        url: url.clone(),
        provider: SearchProvider::Tavily,
        tavily_key: None,
        http: reqwest::Client::new(),
        engine_cooldowns: Arc::new(std::sync::Mutex::new(HashMap::new())),
    }
}

async fn tavily(url: &Url) -> Result<Vec<crate::search::SearchHit>, SearchFailure> {
    client(url)
        .tavily_search(url, "key", "query", 5, None)
        .await
}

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

#[tokio::test]
async fn rejected_status_is_not_retried() {
    let server = mock_server_with_statuses(vec![(404, "{}".into())]).await;
    assert!(tavily(&server.url).await.is_err());
    assert_eq!(server.requests.lock().unwrap().len(), 1);
    server.task.abort();
}

#[tokio::test]
async fn an_exhausted_429_cools_the_engine_down() {
    let server = mock_server_with_statuses(vec![(429, "{}".into()), (429, "{}".into())]).await;
    let client = client(&server.url);
    assert!(
        client
            .tavily_search(&server.url, "key", "query", 5, None)
            .await
            .is_err()
    );
    assert!(
        client.is_engine_cooled_down(SearchProvider::Tavily),
        "the exhausted 429 must set the engine cooldown"
    );
    assert_eq!(server.requests.lock().unwrap().len(), 2);
    server.task.abort();
}

async fn count_transport_attempts(retry_transport: bool) -> u32 {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let address = listener.local_addr().unwrap();
    let accepted = Arc::new(AtomicU32::new(0));
    let counter = accepted.clone();
    let task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            counter.fetch_add(1, Ordering::SeqCst);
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
    let deadline = time::Instant::now() + Duration::from_secs(5);
    let result: Result<(), AttemptFailure<SearchFailure>> =
        crate::retry::run(&policy, Category::AtLeastOnce, deadline, |_ctx| {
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
        })
        .await;
    assert!(result.is_err());
    let attempts = accepted.load(Ordering::SeqCst);
    task.abort();
    attempts
}

#[tokio::test]
async fn transport_failure_through_search_once_is_retried() {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let address = listener.local_addr().unwrap();
    let accepted = Arc::new(AtomicU32::new(0));
    let counter = accepted.clone();
    let task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            counter.fetch_add(1, Ordering::SeqCst);
            drop(stream);
        }
    });
    let url = Url::parse(&format!("http://{address}/")).unwrap();
    assert!(tavily(&url).await.is_err());
    assert_eq!(accepted.load(Ordering::SeqCst), 2);
    task.abort();
}

#[tokio::test]
async fn transport_failure_without_retry_runs_once() {
    assert_eq!(count_transport_attempts(false).await, 1);
}

#[tokio::test]
async fn transport_failure_with_retry_runs_twice() {
    assert_eq!(count_transport_attempts(true).await, 2);
}
