use crate::chat_search_selector_client::*;
use crate::chat_search_selector_policy::SelectorMessage;
use crate::test_support::*;
use crate::*;
use serde_json::json;

fn chat_for(url: &Url) -> ChatConfig {
    ChatConfig::new(
        url.clone(),
        "test-key".into(),
        "test-model".into(),
        url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    )
}

fn messages() -> Vec<SelectorMessage> {
    vec![
        SelectorMessage {
            role: "system".to_owned(),
            content: "sys".to_owned(),
        },
        SelectorMessage {
            role: "user".to_owned(),
            content: "usr".to_owned(),
        },
    ]
}

fn valid_reply() -> String {
    json!({
        "choices": [{
            "message": {"content": "{\"selected_ids\":[\"C01\"]}"},
            "finish_reason": "stop"
        }],
        "usage": {"prompt_tokens": 11, "completion_tokens": 7}
    })
    .to_string()
}

#[tokio::test]
async fn complete_sends_exact_body_and_parses_usage() {
    let server = mock_server(vec![valid_reply()]).await;
    let chat = chat_for(&server.url);
    let deadline = time::Instant::now() + Duration::from_secs(5);
    let attempt = complete(&chat, &messages(), deadline).await;
    let reply = attempt.reply.unwrap();
    assert_eq!(reply.content, "{\"selected_ids\":[\"C01\"]}");
    assert_eq!(reply.finish_reason.as_deref(), Some("stop"));
    assert_eq!(attempt.usage.unwrap().input_tokens, 11);
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].starts_with("POST /chat/completions "));
    let body = body_of(&requests[0]);
    let object = body.as_object().unwrap();
    assert_eq!(object.len(), 5);
    assert_eq!(body["model"], config().memory.selector_model);
    assert_eq!(body["max_tokens"], 1200);
    assert_eq!(body["temperature"], 0);
    assert_eq!(body["reasoning_effort"], "none");
    assert_eq!(body["messages"].as_array().unwrap().len(), 2);
    assert!(body.get("tools").is_none());
    assert!(body.get("tool_choice").is_none());
    drop(requests);
    server.task.abort();
}

#[tokio::test]
async fn no_retry_on_http_500_and_redirect_refused() {
    let server =
        mock_server_with_statuses(vec![(500, "{}".to_owned()), (200, valid_reply())]).await;
    let chat = chat_for(&server.url);
    let attempt = complete(
        &chat,
        &messages(),
        time::Instant::now() + Duration::from_secs(5),
    )
    .await;
    assert_eq!(attempt.reply.unwrap_err(), "selector_http_error");
    assert_eq!(server.requests.lock().unwrap().len(), 1);
    server.task.abort();

    let redirect = mock_server_with_statuses(vec![(302, String::new())]).await;
    let chat = chat_for(&redirect.url);
    let attempt = complete(
        &chat,
        &messages(),
        time::Instant::now() + Duration::from_secs(5),
    )
    .await;
    assert_eq!(attempt.reply.unwrap_err(), "selector_redirect_refused");
    assert_eq!(redirect.requests.lock().unwrap().len(), 1);
    redirect.task.abort();
}

#[tokio::test]
async fn streaming_cap_rejects_oversized_response() {
    let oversized = "x".repeat(SELECTOR_RESPONSE_MAX_BYTES + 1);
    let server = mock_server(vec![oversized]).await;
    let chat = chat_for(&server.url);
    let attempt = complete(
        &chat,
        &messages(),
        time::Instant::now() + Duration::from_secs(10),
    )
    .await;
    assert_eq!(attempt.reply.unwrap_err(), "selector_response_too_large");
    server.task.abort();
}

#[tokio::test]
async fn malformed_shape_keeps_parsed_usage() {
    let body = json!({
        "usage": {"prompt_tokens": 3, "completion_tokens": 4},
        "choices": []
    })
    .to_string();
    let server = mock_server(vec![body]).await;
    let chat = chat_for(&server.url);
    let attempt = complete(
        &chat,
        &messages(),
        time::Instant::now() + Duration::from_secs(5),
    )
    .await;
    assert_eq!(attempt.reply.unwrap_err(), "selector_malformed_response");
    let usage = attempt.usage.unwrap();
    assert_eq!(usage.input_tokens, 3);
    assert_eq!(usage.output_tokens, 4);
    server.task.abort();
}

#[tokio::test]
async fn expired_deadline_fails_before_any_request() {
    let server = mock_server(vec![valid_reply()]).await;
    let chat = chat_for(&server.url);
    let attempt = complete(
        &chat,
        &messages(),
        time::Instant::now() - Duration::from_millis(1),
    )
    .await;
    assert_eq!(attempt.reply.unwrap_err(), "selector_timeout");
    assert!(server.requests.lock().unwrap().is_empty());
    server.task.abort();
}
