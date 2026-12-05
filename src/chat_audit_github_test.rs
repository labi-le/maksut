use crate::chat_audit_github::{Lookup, lookup};
use crate::test_support::*;
use crate::*;
use serde_json::json;

const FINGERPRINT: &str = "0123456789abcdef";

fn settings(api_base: &str) -> GithubSettings {
    GithubSettings {
        repo: "labi-le/maksut".to_owned(),
        api_base: api_base.trim_end_matches('/').to_owned(),
        timeout_secs: 5,
        max_response_bytes: 64 * 1024,
        cache_ttl_secs: 60,
    }
}

fn search_hit(number: u64) -> String {
    json!({
        "items": [{
            "number": number,
            "title": "chat: пустые ответы",
            "body": format!("self-audit-fingerprint: {FINGERPRINT}")
        }]
    })
    .to_string()
}

fn issue(state: &str, reason: &str, body: &str) -> String {
    json!({
        "number": 42,
        "title": "chat: пустые ответы",
        "body": body,
        "state": state,
        "state_reason": reason,
        "comments": 1
    })
    .to_string()
}

/// A new artifact is appended as exactly one comment.
///
/// # Panics
///
/// Panics when the HTTP fixture or the assertion fails.
#[tokio::test]
async fn new_artifact_posts_one_comment() {
    let server = mock_server(vec![
        search_hit(42),
        issue(
            "open",
            "",
            "self-audit-fingerprint: 0123456789abcdef\nold artifact",
        ),
        json!([{"body": "old artifact"}]).to_string(),
        json!({"html_url": "https://github.com/labi-le/maksut/issues/42"}).to_string(),
    ])
    .await;
    let outcome = lookup(
        &settings(server.url.as_str()),
        Some("token"),
        FINGERPRINT,
        &["new artifact".to_owned()],
        "2026-12-04",
    )
    .await
    .unwrap();
    assert!(matches!(outcome, Lookup::Updated(42)));
    let requests = server.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 4, "{requests:?}");
    assert!(
        requests[3].starts_with("POST /repos/labi-le/maksut/issues/42/comments"),
        "{}",
        requests[3]
    );
    assert!(requests[3].contains("new artifact"), "{}", requests[3]);
    server.task.abort();
}

/// An artifact already present in the discussion causes no write.
///
/// # Panics
///
/// Panics when the HTTP fixture or the assertion fails.
#[tokio::test]
async fn known_artifact_makes_no_write() {
    let server = mock_server(vec![
        search_hit(42),
        issue("open", "", "self-audit-fingerprint: 0123456789abcdef"),
        json!([{"body": "message_id=227540"}]).to_string(),
    ])
    .await;
    let outcome = lookup(
        &settings(server.url.as_str()),
        Some("token"),
        FINGERPRINT,
        &["message_id=227540".to_owned()],
        "2026-12-04",
    )
    .await
    .unwrap();
    assert!(matches!(outcome, Lookup::Unchanged(42)));
    assert_eq!(server.requests.lock().unwrap().len(), 3);
    server.task.abort();
}

/// A failure closed as completed is reopened before the new comment.
///
/// # Panics
///
/// Panics when the HTTP fixture or the assertion fails.
#[tokio::test]
async fn completed_duplicate_is_reopened() {
    let server = mock_server(vec![
        search_hit(42),
        issue(
            "closed",
            "completed",
            "self-audit-fingerprint: 0123456789abcdef",
        ),
        json!([]).to_string(),
        json!({"state": "open"}).to_string(),
        json!({"html_url": "https://github.com/labi-le/maksut/issues/42"}).to_string(),
    ])
    .await;
    let outcome = lookup(
        &settings(server.url.as_str()),
        Some("token"),
        FINGERPRINT,
        &["message_id=5".to_owned()],
        "2026-12-04",
    )
    .await
    .unwrap();
    assert!(matches!(outcome, Lookup::Updated(42)));
    let requests = server.requests.lock().unwrap().clone();
    assert!(
        requests[3].starts_with("PATCH /repos/labi-le/maksut/issues/42"),
        "{}",
        requests[3]
    );
    assert!(
        requests[3].contains("\"state\":\"open\""),
        "{}",
        requests[3]
    );
    server.task.abort();
}

/// A not-planned duplicate only gets the comment.
///
/// # Panics
///
/// Panics when the HTTP fixture or the assertion fails.
#[tokio::test]
async fn not_planned_duplicate_is_not_reopened() {
    let server = mock_server(vec![
        search_hit(42),
        issue(
            "closed",
            "not_planned",
            "self-audit-fingerprint: 0123456789abcdef",
        ),
        json!([]).to_string(),
        json!({"html_url": "https://github.com/labi-le/maksut/issues/42"}).to_string(),
    ])
    .await;
    let outcome = lookup(
        &settings(server.url.as_str()),
        Some("token"),
        FINGERPRINT,
        &["message_id=6".to_owned()],
        "2026-12-04",
    )
    .await
    .unwrap();
    assert!(matches!(outcome, Lookup::Updated(42)));
    let requests = server.requests.lock().unwrap().clone();
    assert!(
        requests.iter().all(|line| !line.starts_with("PATCH")),
        "{requests:?}"
    );
    server.task.abort();
}

/// Without a token the caller must fall back to queue-only deduplication.
///
/// # Panics
///
/// Panics when the assertion fails.
#[tokio::test]
async fn missing_token_is_an_error() {
    let error = lookup(
        &settings("http://127.0.0.1:9/"),
        None,
        FINGERPRINT,
        &["artifact".to_owned()],
        "2026-12-04",
    )
    .await
    .unwrap_err();
    assert!(error.contains("GITHUB_TOKEN"), "{error}");
}

/// An empty search result means the finding is new.
///
/// # Panics
///
/// Panics when the HTTP fixture or the assertion fails.
#[tokio::test]
async fn absent_issue_is_not_found() {
    let server = mock_server(vec![json!({"items": []}).to_string()]).await;
    let outcome = lookup(
        &settings(server.url.as_str()),
        Some("token"),
        FINGERPRINT,
        &["artifact".to_owned()],
        "2026-12-04",
    )
    .await
    .unwrap();
    assert!(matches!(outcome, Lookup::NotFound));
    server.task.abort();
}
/// A shorter count is not the same artifact as a longer one.
///
/// # Panics
///
/// Panics when the HTTP fixture or the assertion fails.
#[tokio::test]
async fn artifact_prefix_of_longer_count_is_new() {
    let server = mock_server(vec![
        search_hit(42),
        issue(
            "open",
            "",
            "self-audit-fingerprint: 0123456789abcdef\n429 host x10",
        ),
        json!([]).to_string(),
        json!({"html_url": "https://github.com/labi-le/maksut/issues/42"}).to_string(),
    ])
    .await;
    let outcome = lookup(
        &settings(server.url.as_str()),
        Some("token"),
        FINGERPRINT,
        &["429 host x1".to_owned()],
        "2026-12-04",
    )
    .await
    .unwrap();
    assert!(matches!(outcome, Lookup::Updated(42)));
    let requests = server.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 4, "{requests:?}");
    assert!(requests[3].contains("429 host x1"), "{}", requests[3]);
    server.task.abort();
}

/// The exact count stays known and produces no write.
///
/// # Panics
///
/// Panics when the HTTP fixture or the assertion fails.
#[tokio::test]
async fn exact_artifact_is_known() {
    let server = mock_server(vec![
        search_hit(42),
        issue(
            "open",
            "",
            "self-audit-fingerprint: 0123456789abcdef\n429 host x1",
        ),
        json!([]).to_string(),
    ])
    .await;
    let outcome = lookup(
        &settings(server.url.as_str()),
        Some("token"),
        FINGERPRINT,
        &["429 host x1".to_owned()],
        "2026-12-04",
    )
    .await
    .unwrap();
    assert!(matches!(outcome, Lookup::Unchanged(42)));
    assert_eq!(server.requests.lock().unwrap().len(), 3);
    server.task.abort();
}
/// Artifacts in older comment pages are still recognised as known.
///
/// # Panics
///
/// Panics when the HTTP fixture or the assertion fails.
#[tokio::test]
async fn artifacts_in_older_comment_pages_are_known() {
    let comments = |count: usize, body: &str| {
        let items: Vec<Value> = vec![json!({"body": body}); count];
        json!(items).to_string()
    };
    let server = mock_server(vec![
        search_hit(42),
        json!({
            "number": 42_i64,
            "title": "chat: пустые ответы",
            "body": "self-audit-fingerprint: 0123456789abcdef",
            "state": "open",
            "state_reason": null,
            "comments": 25_i64
        })
        .to_string(),
        comments(20, "429 host x7"),
        comments(5, "другое"),
    ])
    .await;
    let outcome = lookup(
        &settings(server.url.as_str()),
        Some("token"),
        FINGERPRINT,
        &["429 host x7".to_owned()],
        "2026-12-04",
    )
    .await
    .unwrap();
    assert!(matches!(outcome, Lookup::Unchanged(42)));
    assert_eq!(server.requests.lock().unwrap().len(), 4);
    server.task.abort();
}
/// The character cap is spent on the newest comments first.
///
/// # Panics
///
/// Panics when the HTTP fixture or the assertion fails.
#[tokio::test]
async fn newest_comments_are_read_before_the_cap() {
    let long = "x".repeat(6000);
    let old_page: Vec<Value> = vec![json!({"body": long}); 20];
    let new_page: Vec<Value> = vec![json!({"body": "429 host x7"}); 20];
    let server = mock_server(vec![
        search_hit(42),
        json!({
            "number": 42_i64,
            "title": "chat: пустые ответы",
            "body": "self-audit-fingerprint: 0123456789abcdef",
            "state": "open",
            "state_reason": null,
            "comments": 40_i64
        })
        .to_string(),
        json!(new_page).to_string(),
        json!(old_page).to_string(),
    ])
    .await;
    let outcome = lookup(
        &settings(server.url.as_str()),
        Some("token"),
        FINGERPRINT,
        &["429 host x7".to_owned()],
        "2026-12-04",
    )
    .await
    .unwrap();
    assert!(matches!(outcome, Lookup::Unchanged(42)));
    let requests = server.requests.lock().unwrap().clone();
    assert!(requests[2].contains("page=2"), "{}", requests[2]);
    assert_eq!(requests.len(), 4, "{requests:?}");
    server.task.abort();
}
