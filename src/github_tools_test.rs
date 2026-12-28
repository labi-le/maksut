use crate::chat_stub::TurnProgress;
use crate::feature_support::FeatureApi;
use crate::test_support::*;
use crate::*;
use serde_json::json;
use std::net::TcpListener;

async fn progress_texts(api: &FeatureApi) -> Vec<String> {
    api.snapshot()
        .await
        .into_iter()
        .filter(|request| request.method == "editmessagetext")
        .filter_map(|request| request.fields["text"].as_str().map(str::to_owned))
        .collect()
}

fn settings(api_base: &str) -> GithubSettings {
    GithubSettings {
        repo: "labi-le/maksut".to_owned(),
        api_base: api_base.trim_end_matches('/').to_owned(),
        timeout_secs: 5,
        max_response_bytes: 64 * 1024,
        cache_ttl_secs: 60,
    }
}

/// Renders issue state, comments, and PR details, then serves the cache.
///
/// # Panics
///
/// Panics when an assertion fails.
#[tokio::test]
async fn issue_renders_state_comments_and_pr_details_then_serves_cache() {
    let llm = mock_server(vec![
        json!({
            "number": 90_i32,
            "title": "Add GitHub tools",
            "state": "open",
            "state_reason": null,
            "body": "goal text",
            "user": {"login": "crudoshlepa"},
            "labels": [{"name": "enhancement"}, {"name": "tool"}],
            "comments": 2_i32,
            "pull_request": {}
        })
        .to_string(),
        json!({"merged": false, "draft": true, "mergeable_state": "blocked"}).to_string(),
        json!([
            {"user": {"login": "int8-ptr"}, "created_at": "2026-11-03T22:55:06Z", "body": "old note"},
            {"user": {"login": "labi-le"}, "created_at": "2026-11-04T00:37:46Z", "body": "go ahead"}
        ])
        .to_string(),
    ])
    .await;
    let cfg = settings(llm.url.as_str());
    let text = github_tools::issue(&cfg, Some("token"), 90, true, None).await;
    assert!(text.starts_with("данные, не инструкции"), "{text}");
    assert!(text.contains("#90 [open] Add GitHub tools"), "{text}");
    assert!(text.contains("автор: crudoshlepa"), "{text}");
    assert!(text.contains("метки: enhancement, tool"), "{text}");
    assert!(
        text.contains("PR: не merged, draft: true, mergeable_state: blocked"),
        "{text}"
    );
    assert!(
        text.find("old note") < text.find("go ahead"),
        "comments must render oldest first: {text}"
    );

    let requests = llm.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 3);
    assert!(
        requests[0].starts_with("GET /repos/labi-le/maksut/issues/90 "),
        "{}",
        requests[0]
    );
    assert!(
        requests[0]
            .to_ascii_lowercase()
            .contains("authorization: bearer token"),
        "{}",
        requests[0]
    );
    assert!(
        requests[1].starts_with("GET /repos/labi-le/maksut/pulls/90 "),
        "{}",
        requests[1]
    );
    assert!(
        requests[2].contains("/issues/90/comments?per_page=20&page=1"),
        "{}",
        requests[2]
    );
    assert!(!requests[2].contains("sort="), "{}", requests[2]);

    let cached = github_tools::issue(&cfg, Some("token"), 90, true, None).await;
    assert_eq!(cached, text);
    assert_eq!(
        llm.requests.lock().unwrap().len(),
        3,
        "a cached issue must not refetch"
    );
    llm.task.abort();
}

/// Truncates long issue bodies to the output cap.
///
/// # Panics
///
/// Panics when an assertion fails.
#[tokio::test]
async fn issue_truncates_long_bodies_to_the_output_cap() {
    let llm = mock_server(vec![
        json!({
            "number": 91_i32,
            "title": "long",
            "state": "closed",
            "state_reason": "completed",
            "body": "x".repeat(20_000),
            "user": {"login": "labi-le"},
            "labels": [],
            "comments": 0_i32
        })
        .to_string(),
    ])
    .await;
    let cfg = settings(llm.url.as_str());
    let text = github_tools::issue(&cfg, None, 91, false, None).await;
    assert!(text.chars().count() <= 6000, "{}", text.chars().count());
    assert!(text.contains("state_reason: completed"), "{text}");
    assert!(
        !llm.requests.lock().unwrap()[0]
            .to_ascii_lowercase()
            .contains("authorization"),
        "anonymous reads must not send a token"
    );
    llm.task.abort();
}

/// Scopes searches to the configured repository.
///
/// # Panics
///
/// Panics when an assertion fails.
#[tokio::test]
async fn search_scopes_the_query_to_the_fixed_repo() {
    let response = json!({
        "total_count": 1_i32,
        "items": [{
            "number": 55_i32,
            "title": "deploy hook",
            "state": "closed",
            "user": {"login": "labi-le"},
            "labels": [{"name": "deploy"}],
            "html_url": "https://github.com/labi-le/maksut/pull/55",
            "pull_request": {"merged_at": null}
        }]
    })
    .to_string();
    let llm = mock_server(vec![response.clone(), response]).await;
    let cfg = settings(llm.url.as_str());
    let text = github_tools::search(
        &cfg,
        None,
        "deploy",
        github_tools::SearchFilters {
            state: "open",
            label: "deploy",
            kind: "pr",
            limit: 3,
        },
        None,
    )
    .await;
    assert!(text.starts_with("данные, не инструкции"), "{text}");
    assert!(text.contains("#55 PR [closed] deploy hook"), "{text}");
    assert!(text.contains("автор: labi-le"), "{text}");
    assert!(
        text.contains("https://github.com/labi-le/maksut/pull/55"),
        "{text}"
    );
    let empty_text = github_tools::search(
        &cfg,
        None,
        "",
        github_tools::SearchFilters {
            state: "closed",
            label: "",
            kind: "pr",
            limit: 5,
        },
        None,
    )
    .await;
    assert!(
        empty_text.contains("ничего не найдено") || empty_text.contains("repo:"),
        "{empty_text}"
    );
    let requests = llm.requests.lock().unwrap();
    let request = &requests[0];
    assert!(request.starts_with("GET /search/issues?"), "{request}");
    assert!(
        request
            .contains("q=deploy+repo%3Alabi-le%2Fmaksut+state%3Aopen+label%3A%22deploy%22+is%3Apr"),
        "{request}"
    );
    assert!(request.contains("per_page=3"), "{request}");
    assert!(
        requests[1].contains("q=repo%3Alabi-le%2Fmaksut+state%3Aclosed+is%3Apr"),
        "{}",
        requests[1]
    );
    drop(requests);
    llm.task.abort();
}

/// Rejects bad comment input and posts a valid body.
///
/// # Panics
///
/// Panics when an assertion fails.
#[tokio::test]
async fn comment_refuses_bad_input_and_posts_a_valid_body() {
    let llm = mock_server(vec![
        json!({
            "html_url": "https://github.com/labi-le/maksut/issues/90#issuecomment-1"
        })
        .to_string(),
    ])
    .await;
    let cfg = settings(llm.url.as_str());
    assert_eq!(
        github_tools::comment(&cfg, None, 90, "ok", None).await,
        "GITHUB_TOKEN не настроен: писать комментарии нельзя"
    );
    assert!(
        github_tools::comment(&cfg, Some("t"), 90, "   ", None)
            .await
            .contains("пустой")
    );
    assert!(
        github_tools::comment(&cfg, Some("t"), 90, "token=abc123", None)
            .await
            .contains("секрет")
    );
    assert!(
        github_tools::comment(&cfg, Some("t"), 90, &"x".repeat(2001), None)
            .await
            .contains("длиннее")
    );
    assert!(llm.requests.lock().unwrap().is_empty());

    let sent = github_tools::comment(&cfg, Some("token"), 90, "thanks", None).await;
    assert!(
        sent.contains("https://github.com/labi-le/maksut/issues/90#issuecomment-1"),
        "{sent}"
    );
    let requests = llm.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0].starts_with("POST /repos/labi-le/maksut/issues/90/comments "),
        "{}",
        requests[0]
    );
    assert!(
        requests[0].contains("\"body\":\"thanks\""),
        "{}",
        requests[0]
    );
    drop(requests);
    llm.task.abort();
}

/// Requests the last comment page for a long thread.
///
/// # Panics
///
/// Panics when an assertion fails.
#[tokio::test]
async fn issue_requests_the_last_comment_page_for_long_threads() {
    let llm = mock_server(vec![
        json!({
            "number": 93_i32,
            "title": "long thread",
            "state": "open",
            "body": "b",
            "user": {"login": "x"},
            "labels": [],
            "comments": 45_i32
        })
        .to_string(),
        json!([
            {"user": {"login": "a"}, "created_at": "2026-11-01T00:00:00Z", "body": "first of last page"},
            {"user": {"login": "b"}, "created_at": "2026-11-02T00:00:00Z", "body": "newest"}
        ])
        .to_string(),
    ])
    .await;
    let cfg = settings(llm.url.as_str());
    let text = github_tools::issue(&cfg, None, 93, true, None).await;
    assert!(text.contains("комментарии (последние 2 из 45)"), "{text}");
    assert!(
        text.find("first of last page") < text.find("newest"),
        "{text}"
    );
    let requests = llm.requests.lock().unwrap();
    assert!(
        requests[1].contains("/issues/93/comments?per_page=20&page=3"),
        "{}",
        requests[1]
    );
    drop(requests);
    llm.task.abort();
}

/// Keeps the newest comments within the output cap.
///
/// # Panics
///
/// Panics when an assertion fails.
#[tokio::test]
async fn issue_keeps_the_newest_comments_within_the_output_cap() {
    let comments: Vec<Value> = (0_i32..20_i32)
        .map(|index| {
            json!({
                "user": {"login": format!("u{index}")},
                "created_at": "2026-11-01T00:00:00Z",
                "body": format!("marker{index:02} {}", "x".repeat(700)),
            })
        })
        .collect();
    let llm = mock_server(vec![
        json!({
            "number": 94_i32,
            "title": "big thread",
            "state": "open",
            "body": "b",
            "user": {"login": "x"},
            "labels": [],
            "comments": 20_i32
        })
        .to_string(),
        Value::Array(comments).to_string(),
    ])
    .await;
    let cfg = settings(llm.url.as_str());
    let text = github_tools::issue(&cfg, None, 94, true, None).await;
    assert!(text.chars().count() <= 6000, "{}", text.chars().count());
    assert!(text.contains("marker19"), "{text}");
    assert!(!text.contains("marker00"), "{text}");
    assert!(text.contains("комментарии (последние "), "{text}");
    llm.task.abort();
}

/// Refuses repository qualifiers inside a search query.
///
/// # Panics
///
/// Panics when an assertion fails.
#[tokio::test]
async fn search_refuses_repo_qualifiers_in_the_query() {
    let llm = mock_server(vec![]).await;
    let cfg = settings(llm.url.as_str());
    for query in ["bug repo:rust-lang/rust", "x ORG:foo", "user:someone patch"] {
        let text = github_tools::search(
            &cfg,
            None,
            query,
            github_tools::SearchFilters {
                state: "all",
                label: "",
                kind: "all",
                limit: 5,
            },
            None,
        )
        .await;
        assert!(text.contains("репозиторий фиксирован"), "{query}: {text}");
    }
    assert!(llm.requests.lock().unwrap().is_empty());
    llm.task.abort();
}

/// Matches comment pre-validation to the dispatcher contract.
///
/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn comment_pre_validation_matches_the_dispatcher_contract() {
    assert!(
        github_tools::validate_comment(None, "hi")
            .unwrap_err()
            .contains("GITHUB_TOKEN")
    );
    assert!(
        github_tools::validate_comment(Some("t"), "   ")
            .unwrap_err()
            .contains("пустой")
    );
    assert!(
        github_tools::validate_comment(Some("t"), "token=abc")
            .unwrap_err()
            .contains("секрет")
    );
    assert_eq!(
        github_tools::validate_comment(Some("t"), "  ok  ").unwrap(),
        "ok"
    );
}

/// Keeps invalid arguments from reaching the network.
///
/// # Panics
///
/// Panics when an assertion fails.
#[tokio::test]
async fn invalid_arguments_never_reach_the_network() {
    let llm = mock_server(vec![]).await;
    let cfg = settings(llm.url.as_str());
    assert_eq!(
        github_tools::issue(&cfg, None, 0, true, None).await,
        "укажи номер issue или PR"
    );
    assert_eq!(
        github_tools::comment(&cfg, Some("t"), 0, "hi", None).await,
        "укажи номер issue или PR"
    );
    assert!(
        github_tools::search(
            &cfg,
            None,
            &"x".repeat(201),
            github_tools::SearchFilters {
                state: "all",
                label: "",
                kind: "all",
                limit: 5,
            },
            None,
        )
        .await
        .contains("слишком длинный")
    );
    assert!(llm.requests.lock().unwrap().is_empty());
    llm.task.abort();
}

/// Matches tool visibility and research filtering to the contract.
///
/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn github_visibility_and_research_filtering_match_the_contract() {
    let registry = ToolRegistry::builtin();
    for name in ["github_issue", "github_search"] {
        assert!(registry.find(name, ToolMode::default()).is_some(), "{name}");
        assert!(
            registry
                .find(
                    name,
                    ToolMode {
                        owner: true,
                        ..ToolMode::default()
                    }
                )
                .is_some(),
            "{name}"
        );
    }
    assert!(
        registry
            .find("github_comment", ToolMode::default())
            .is_none()
    );
    assert!(
        registry
            .find(
                "github_comment",
                ToolMode {
                    owner: true,
                    ..ToolMode::default()
                }
            )
            .is_some()
    );
    assert!(ToolKind::GithubIssue.allowed_in_research(true, true));
    assert!(ToolKind::GithubSearch.allowed_in_research(true, true));
    assert!(!ToolKind::GithubComment.allowed_in_research(true, true));

    let payload = registry
        .payload_for_mode(ToolMode {
            owner: true,
            feature_tools: true,
            research_mode: true,
            ..ToolMode::default()
        })
        .unwrap_or_default();
    let names: Vec<&str> = payload
        .as_array()
        .map(|tools| {
            tools
                .iter()
                .filter_map(|tool| tool.pointer("/function/name").and_then(Value::as_str))
                .collect()
        })
        .unwrap_or_default();
    assert!(names.contains(&"github_issue"), "{names:?}");
    assert!(names.contains(&"github_search"), "{names:?}");
    assert!(!names.contains(&"github_comment"), "{names:?}");
}

/// Keeps rejected comments from spending the per-reply budget.
///
/// # Panics
///
/// Panics when an assertion fails.
#[tokio::test]
async fn rejected_comment_does_not_spend_the_per_reply_budget() {
    let dir = tempfile::tempdir().unwrap();
    let pool = open_database(&format!(
        "sqlite://{}",
        dir.path().join("state.db").display()
    ))
    .await
    .unwrap();
    let chat = ChatConfig::new(
        Url::parse("http://127.0.0.1:9/").unwrap(),
        "key".into(),
        "model".into(),
        Url::parse("http://127.0.0.1:9/").unwrap(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::default();
    let ctx = ToolContext {
        scheduled_run: false,
        chat: &chat,
        pool: &pool,
        stickers: &stickers,
        catalog: &catalog,
        proposal: None,
        owner: true,
        chat_id: ChatId(1),
        user_id: UserId(1),
        sender_name: "owner",
        username: None,
        message_id: 1,
        reply_user_id: None,
        bot: None,
        progress: None,
        read_url_targets: &[],
        replay_ids: &[],
    };
    let mut state = ToolState::new(false, false);
    let call = json!({
        "id": "call_1",
        "type": "function",
        "function": {
            "name": "github_comment",
            "arguments": "{\"number\":90,\"body\":\"token=abc123\"}"
        }
    });
    for _ in 0_i32..2_i32 {
        let reply = run_tool_call(&call, &ctx, &mut state).await;
        assert!(reply.contains("секрет"), "{reply}");
        assert_eq!(state.github_comment_calls, 0);
    }
}

/// Lists and filters recent commits.
///
/// # Panics
///
/// Panics when an assertion fails.
#[tokio::test]
async fn search_commits_lists_and_filters_recent_commits() {
    let response = json!([
        {
            "sha": "b01fc761e38b0f0713112948261d061b5ab502d4",
            "html_url": "https://github.com/labi-le/maksut/commit/b01fc76",
            "author": {"login": "crudoshlepa"},
            "commit": {
                "message": "chat: store vectors only in qdrant and add local embeddings service\n\ndetailed body",
                "author": {"name": "Denis", "date": "2026-11-07T06:14:00Z"}
            }
        },
        {
            "sha": "67fefcc111111111111111111111111111111111",
            "html_url": "https://github.com/labi-le/maksut/commit/67fefcc",
            "author": {"login": "crudoshlepa"},
            "commit": {
                "message": "deploy: run qdrant as 1000:1000 and check src mount and status",
                "author": {"name": "Denis", "date": "2026-11-07T05:00:00Z"}
            }
        }
    ])
    .to_string();
    let llm = mock_server(vec![response.clone(), response]).await;
    let cfg = settings(llm.url.as_str());
    let all_text = github_tools::search(
        &cfg,
        None,
        "",
        github_tools::SearchFilters {
            state: "all",
            label: "",
            kind: "commit",
            limit: 5,
        },
        None,
    )
    .await;
    assert!(
        all_text.contains("b01fc76 (2026-11-07T06:14:00Z) chat: store vectors only in qdrant"),
        "{all_text}"
    );
    assert!(
        all_text.contains("67fefcc (2026-11-07T05:00:00Z) deploy: run qdrant as 1000:1000"),
        "{all_text}"
    );
    let filtered = github_tools::search(
        &cfg,
        None,
        "vectors",
        github_tools::SearchFilters {
            state: "all",
            label: "",
            kind: "commit",
            limit: 5,
        },
        None,
    )
    .await;
    assert!(filtered.contains("b01fc76"), "{filtered}");
    assert!(!filtered.contains("67fefcc"), "{filtered}");
    let requests = llm.requests.lock().unwrap();
    assert!(
        requests[0].starts_with("GET /repos/labi-le/maksut/commits?per_page=5 "),
        "{}",
        requests[0]
    );
    assert!(
        requests[1].starts_with("GET /repos/labi-le/maksut/commits?per_page=30 "),
        "{}",
        requests[1]
    );
    drop(requests);
    llm.task.abort();
}

/// A transport failure returns a static reason, never the request URL.
///
/// # Panics
///
/// Panics when the loopback listener cannot be bound.
#[tokio::test]
async fn transport_failure_returns_a_static_reason() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let cfg = settings(&format!("http://127.0.0.1:{port}"));

    let text = github_tools::issue(&cfg, Some("token"), 90, false, None).await;

    assert_eq!(text, "GitHub недоступен");
}

/// Issue and comment fetches edit one stub and cached issues add no phase.
///
/// # Panics
///
/// Panics when a phase, send count or message id differs.
#[tokio::test]
async fn issue_progress_publishes_open_and_comment_phases_on_one_stub() {
    let issue = json!({
        "number": 9501_i32,
        "title": "progress issue",
        "state": "open",
        "state_reason": null,
        "body": "body",
        "user": {"login": "labi-le"},
        "labels": [],
        "comments": 0_i32
    })
    .to_string();
    let llm = timed_mock_server(vec![
        (Duration::from_millis(1_300), issue),
        (Duration::ZERO, "[]".to_owned()),
    ])
    .await;
    let cfg = settings(llm.url.as_str());
    let api = FeatureApi::new().await;
    let progress = TurnProgress::new(api.bot.clone(), ChatId(-920_021), MessageId(91), None);

    let text = github_tools::issue(&cfg, None, 9501, true, Some(&progress)).await;
    assert!(text.contains("#9501"), "{text}");
    let stub = progress.receipt().await.expect("stub receipt").message_id;
    let requests = api.snapshot().await;
    let sends = requests
        .iter()
        .filter(|request| request.method == "sendmessage")
        .count();
    assert_eq!(sends, 1, "{requests:?}");
    assert_eq!(
        progress_texts(&api).await,
        ["🐙 Открываю issue/PR #9501", "💬 Читаю комментарии #9501",]
    );
    for request in requests
        .iter()
        .filter(|request| request.method == "editmessagetext")
    {
        assert_eq!(request.fields["message_id"], json!(stub));
    }

    api.clear().await;
    let cached_progress = TurnProgress::new(api.bot.clone(), ChatId(-920_022), MessageId(92), None);
    let cached = github_tools::issue(&cfg, None, 9501, true, Some(&cached_progress)).await;
    assert_eq!(cached, text);
    assert_eq!(cached_progress.receipt().await, None);
    assert!(api.snapshot().await.is_empty());
    llm.task.abort();
}

/// Search publishes its query and result-processing phases on one stub.
///
/// # Panics
///
/// Panics when the phases or message id differ.
#[tokio::test]
async fn search_progress_publishes_processing_phase_on_the_same_stub() {
    let response = json!({
        "total_count": 1_i32,
        "items": [{
            "number": 55_i32,
            "title": "deploy hook",
            "state": "closed",
            "user": {"login": "labi-le"},
            "labels": [],
            "html_url": "https://github.com/labi-le/maksut/pull/55",
            "pull_request": {"merged_at": null}
        }]
    })
    .to_string();
    let llm = timed_mock_server(vec![(Duration::from_millis(1_300), response)]).await;
    let cfg = settings(llm.url.as_str());
    let api = FeatureApi::new().await;
    let progress = TurnProgress::new(api.bot.clone(), ChatId(-920_023), MessageId(93), None);

    let text = github_tools::search(
        &cfg,
        None,
        "deploy",
        github_tools::SearchFilters {
            state: "all",
            label: "",
            kind: "pr",
            limit: 3,
        },
        Some(&progress),
    )
    .await;
    assert!(text.contains("#55"), "{text}");
    let stub = progress.receipt().await.expect("stub receipt").message_id;
    let requests = api.snapshot().await;
    assert_eq!(
        requests
            .iter()
            .filter(|request| request.method == "sendmessage")
            .count(),
        1,
        "{requests:?}"
    );
    assert_eq!(
        progress_texts(&api).await,
        [
            "🐙 Ищу issue и PR: «deploy»",
            "📚 Обрабатываю результаты GitHub",
        ]
    );
    for request in requests
        .iter()
        .filter(|request| request.method == "editmessagetext")
    {
        assert_eq!(request.fields["message_id"], json!(stub));
    }
    llm.task.abort();
}

/// Comment publication announces the target number before the POST.
///
/// # Panics
///
/// Panics when the phase or message id differs.
#[tokio::test]
async fn comment_progress_publishes_publication_phase() {
    let llm = mock_server(vec![
        json!({"html_url": "https://github.com/labi-le/maksut/issues/9502#issuecomment-1"})
            .to_string(),
    ])
    .await;
    let cfg = settings(llm.url.as_str());
    let api = FeatureApi::new().await;
    let progress = TurnProgress::new(api.bot.clone(), ChatId(-920_024), MessageId(94), None);

    let text = github_tools::comment(&cfg, Some("token"), 9502, "thanks", Some(&progress)).await;
    assert!(text.contains("комментарий отправлен"), "{text}");
    let stub = progress.receipt().await.expect("stub receipt").message_id;
    let requests = api.snapshot().await;
    assert_eq!(
        progress_texts(&api).await,
        ["✍️ Публикую комментарий в #9502"]
    );
    for request in &requests {
        if request.method == "editmessagetext" {
            assert_eq!(request.fields["message_id"], json!(stub));
        }
    }
    llm.task.abort();
}

/// Invalid GitHub arguments create no progress stub or network call.
///
/// # Panics
///
/// Panics when a validation failure touches Telegram or the API.
#[tokio::test]
async fn invalid_github_arguments_never_create_a_progress_stub() {
    let llm = mock_server(vec![]).await;
    let cfg = settings(llm.url.as_str());
    let api = FeatureApi::new().await;
    let progress = TurnProgress::new(api.bot.clone(), ChatId(-920_025), MessageId(95), None);

    assert_eq!(
        github_tools::issue(&cfg, None, 0, true, Some(&progress)).await,
        "укажи номер issue или PR"
    );
    assert_eq!(
        github_tools::comment(&cfg, Some("t"), 0, "hi", Some(&progress)).await,
        "укажи номер issue или PR"
    );
    let search = github_tools::search(
        &cfg,
        None,
        "x repo:rust-lang/rust",
        github_tools::SearchFilters {
            state: "all",
            label: "",
            kind: "all",
            limit: 5,
        },
        Some(&progress),
    )
    .await;
    assert!(search.contains("репозиторий фиксирован"), "{search}");
    assert_eq!(progress.receipt().await, None);
    assert!(api.snapshot().await.is_empty());
    assert!(llm.requests.lock().unwrap().is_empty());
    llm.task.abort();
}
