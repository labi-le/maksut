use crate::chat::round_request;
use crate::test_support::*;
use crate::test_support::{chat_reply, chat_reply_with_proposal};
use crate::*;
use serde_json::json;

async fn status_cap_reasoning_mock(responses: Vec<String>) -> MockServer {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let address = listener.local_addr().unwrap();
    let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
    let captured = Arc::clone(&requests);
    let queue = Arc::new(std::sync::Mutex::new(responses));
    let task = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let captured = Arc::clone(&captured);
            let queue = Arc::clone(&queue);
            drop(tokio::spawn(async move {
                let mut buffer = Vec::new();
                let mut chunk = [0_u8; 4096];
                loop {
                    let read = stream.read(&mut chunk).await.unwrap_or(0);
                    if read == 0 {
                        break;
                    }
                    buffer.extend_from_slice(&chunk[..read]);
                    if let Some(head_end) = test_find(&buffer, b"\r\n\r\n") {
                        let head =
                            String::from_utf8_lossy(&buffer[..head_end]).to_ascii_lowercase();
                        let length = head
                            .lines()
                            .find_map(|line| {
                                line.strip_prefix("content-length:")
                                    .map(|value| value.trim().parse::<usize>().unwrap_or(0))
                            })
                            .unwrap_or(0);
                        if buffer.len() >= head_end.saturating_add(4).saturating_add(length) {
                            break;
                        }
                    }
                }
                let request = String::from_utf8_lossy(&buffer).into_owned();
                captured.lock().unwrap().push(request.clone());
                let body = body_of(&request);
                let status_capped = body.get("max_tokens").and_then(Value::as_u64)
                    == Some(u64::from(config().chat.status_max_tokens))
                    && body.get("reasoning_effort").and_then(Value::as_str) != Some("none");
                let payload = if status_capped {
                    r#"{"choices":[{"finish_reason":"length","message":{"role":"assistant","content":""}}]}"#
                        .to_owned()
                } else {
                    let mut pending = queue.lock().unwrap();
                    if pending.is_empty() {
                        r#"{"choices":[{"message":{"role":"assistant","content":""}}]}"#.to_owned()
                    } else {
                        pending.remove(0)
                    }
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                    payload.len()
                );
                drop(stream.write_all(response.as_bytes()).await);
            }));
        }
    });
    MockServer {
        url: Url::parse(&format!("http://{address}/")).unwrap(),
        requests,
        task,
    }
}

/// # Panics
///
/// Panics when the mock server setup or an assertion fails.
#[tokio::test]
async fn chat_reply_queues_a_feature_through_the_tool() {
    let dir = tempfile::tempdir().unwrap();
    let pool = open_database(&format!(
        "sqlite://{}",
        dir.path().join("state.db").display()
    ))
    .await
    .unwrap();
    let llm = mock_server(vec![
        r#"{"choices":[{"message":{"role":"assistant","content":null,"tool_calls":[{"id":"call_1","type":"function","function":{"name":"propose_feature","arguments":"{\"goal\":\"разреши ходить по сайтам\"}"}}]}}]}"#.into(),
        r#"{"choices":[{"message":{"role":"assistant","content":"записал"}}]}"#.into(),
    ]).await;
    let config = ChatConfig::new(
        llm.url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let proposal = FeatureProposal {
        dir: dir.path().join("self-improve"),
        owner_id: UserId(2),
    };
    let reply = chat_reply_with_proposal!(
        &config,
        &pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::default(),
        ChatId(1),
        UserId(2),
        "tester",
        5_i32,
        true,
        "разреши себе ходить по сайтам",
        None,
        Some(&proposal),
    )
    .await
    .unwrap();
    assert_eq!(reply.text, "записал");
    let files: Vec<_> = fs::read_dir(proposal.dir.join("inbox"))
        .unwrap()
        .filter_map(Result::ok)
        .collect();
    assert_eq!(files.len(), 1);
    let value: Value = serde_json::from_slice(&fs::read(files[0].path()).unwrap()).unwrap();
    assert_eq!(value["goal"], "разреши ходить по сайтам");
    assert_eq!(value["proposed_by"], 2_i64);
    assert_eq!(value["id"], "propose-2");
    assert_eq!(value["username"], "");
    llm.task.abort();
}

fn marker_exists(root: &Path, dir: &str, id: &str) -> bool {
    root.join(dir).join(format!("{id}.json")).exists()
}

const REFINES_PARENT: &str = "plan-1793270374-1002045081420-214537";

fn planned_parent(root: &Path) {
    write_outbox(
        root,
        &format!("{REFINES_PARENT}.json"),
        json!({
            "id": REFINES_PARENT,
            "status": "proposed",
            "requested_by": 2_i64,
            "goal": "сделай кнопку",
            "spec": "старая спека",
            "review": "старое ревью",
            "created_at": 1_i64,
        }),
    );
}

fn queued_children(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir.join("inbox"))
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect()
}

/// # Panics
///
/// Panics when a request body is malformed or the tool scoping assertion fails.
fn assert_feature_tool_scoping(requests: &[String]) {
    assert!(requests.len() > 1, "expected owner and non-owner requests");
    let owner_tools = body_of(&requests[0])["tools"].as_array().unwrap().clone();
    for name in ["feature_status", "feature_confirmation"] {
        assert!(
            owner_tools
                .iter()
                .any(|tool| tool["function"]["name"] == name),
            "{name}"
        );
    }
    let non_owner = body_of(&requests[1]);
    let non_owner_tools = non_owner["tools"].as_array().unwrap();
    assert!(
        non_owner_tools
            .iter()
            .any(|tool| tool["function"]["name"] == "feature_status")
    );
    assert!(
        !non_owner_tools
            .iter()
            .any(|tool| tool["function"]["name"] == "feature_confirmation")
    );
    let non_owner_prompt = non_owner["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "system")
        .filter_map(|message| message["content"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(non_owner_prompt.contains("feature_status"));
    assert!(!non_owner_prompt.contains("feature_confirmation"));
}

/// # Panics
///
/// Panics when the mock server setup or an assertion fails.
#[tokio::test]
async fn propose_feature_tool_passes_refines_to_queue() {
    let (_dir, pool) = test_pool().await;
    let root = tempfile::tempdir().unwrap();
    let proposal = FeatureProposal {
        dir: root.path().join("self-improve"),
        owner_id: UserId(2),
    };
    planned_parent(&proposal.dir);
    let arguments = json!({"goal": "добавь кнопку отмены", "refines": "#214537"});
    let llm = mock_server(vec![
        tool_response("propose_feature", arguments),
        reply_response("переделал"),
    ])
    .await;
    let config = ChatConfig::new(
        llm.url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let reply = chat_reply_with_proposal!(
        &config,
        &pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::default(),
        ChatId(2),
        UserId(2),
        "owner",
        5_i32,
        true,
        "переделай план: добавь кнопку отмены",
        None,
        Some(&proposal),
    )
    .await
    .unwrap();
    assert_eq!(reply.text, "переделал");
    let children = queued_children(&proposal.dir);
    assert_eq!(children.len(), 1, "{children:?}");
    let value: Value = serde_json::from_slice(&fs::read(&children[0]).unwrap()).unwrap();
    assert_eq!(value["parent"], REFINES_PARENT);
    assert_eq!(value["previous_spec"], "старая спека");
    assert_eq!(value["feedback"], "добавь кнопку отмены");
    assert_eq!(value["goal"], "сделай кнопку");
    llm.task.abort();
}

/// # Panics
///
/// Panics when the mock server setup or an assertion fails.
#[tokio::test]
async fn propose_feature_tool_rejects_non_owner_refines() {
    let (_dir, pool) = test_pool().await;
    let root = tempfile::tempdir().unwrap();
    let proposal = FeatureProposal {
        dir: root.path().join("self-improve"),
        owner_id: UserId(2),
    };
    planned_parent(&proposal.dir);
    let arguments = json!({"goal": "перепиши спеку", "refines": REFINES_PARENT});
    let llm = mock_server(vec![
        tool_response("propose_feature", arguments),
        reply_response("нельзя"),
    ])
    .await;
    let config = ChatConfig::new(
        llm.url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    drop(
        chat_reply_with_proposal!(
            &config,
            &pool,
            &StickerReplies::for_tests(),
            &StickerCatalog::default(),
            ChatId(2),
            UserId(3),
            "guest",
            6_i32,
            false,
            "перепиши спеку плана",
            None,
            Some(&proposal),
        )
        .await
        .unwrap(),
    );
    let requests = llm.requests.lock().unwrap();
    let result = tool_contents(&requests[1]).join("\n");
    assert!(
        result.contains("дорабатывать план может только владелец"),
        "{result}"
    );
    drop(requests);
    assert_eq!(queued_children(&proposal.dir), Vec::<PathBuf>::new());
    llm.task.abort();
}

/// # Panics
///
/// Panics when the mock server setup or an assertion fails.
#[tokio::test]
async fn owner_gets_feature_status_and_confirmation_tools_non_owner_gets_scoped_status_only() {
    let dir = tempfile::tempdir().unwrap();
    let pool = open_database(&format!(
        "sqlite://{}",
        dir.path().join("state.db").display()
    ))
    .await
    .unwrap();
    let llm = mock_server(vec![
        reply_response("ок"),
        tool_response("feature_status", serde_json::json!({})),
        reply_response("нет доступа"),
    ])
    .await;
    let config = ChatConfig::new(
        llm.url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let proposal = FeatureProposal {
        dir: dir.path().join("self-improve"),
        owner_id: UserId(1),
    };
    let owner_reply = chat_reply_with_proposal!(
        &config,
        &pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::default(),
        ChatId(10),
        UserId(1),
        "tester",
        5_i32,
        true,
        "что там по заявке?",
        None,
        Some(&proposal),
    )
    .await
    .unwrap();
    assert_eq!(owner_reply.text, "ок");
    let non_owner_reply = chat_reply_with_proposal!(
        &config,
        &pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::default(),
        ChatId(10),
        UserId(2),
        "tester",
        6_i32,
        false,
        "что там по заявке?",
        None,
        Some(&proposal),
    )
    .await
    .unwrap();
    assert_eq!(non_owner_reply.text, "нет доступа");

    let requests = llm.requests.lock().unwrap();
    assert_feature_tool_scoping(&requests);
    let tool_result = tool_contents(&requests[2]).join("\n");
    assert!(tool_result.contains("your_requests"), "{tool_result}");
    assert!(
        tool_result.contains("очередь владельца недоступна"),
        "{tool_result}"
    );
    assert!(
        !tool_result.contains("доступно только владельцу"),
        "{tool_result}"
    );
    drop(requests);
    llm.task.abort();
}

/// # Panics
///
/// Panics when the mock server setup or an assertion fails.
#[tokio::test]
async fn feature_tools_require_a_queue_context() {
    let dir = tempfile::tempdir().unwrap();
    let pool = open_database(&format!(
        "sqlite://{}",
        dir.path().join("state.db").display()
    ))
    .await
    .unwrap();
    let llm = mock_server(vec![reply_response("ок")]).await;
    let config = ChatConfig::new(
        llm.url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let reply = chat_reply!(
        &config,
        &pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::default(),
        ChatId(10),
        UserId(1),
        "tester",
        5_i32,
        true,
        "статус?",
        None,
    )
    .await
    .unwrap();
    assert_eq!(reply.text, "ок");
    let requests = llm.requests.lock().unwrap();
    let tools = body_of(&requests[0])["tools"].as_array().unwrap().clone();
    assert!(
        tools
            .iter()
            .any(|tool| tool["function"]["name"] == "web_search")
    );
    for name in ["feature_status", "feature_confirmation"] {
        assert!(
            !tools.iter().any(|tool| tool["function"]["name"] == name),
            "{name}"
        );
    }
    drop(requests);
    llm.task.abort();
}

/// # Panics
///
/// Panics when the mock server setup or an assertion fails.
#[tokio::test]
async fn owner_prompt_contains_live_queue_facts() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("self-improve");
    write_outbox(
        &root,
        "deployed.json",
        json!({
            "id": "deployed", "status": "deployed", "requested_by": 1_i64,
            "goal": "done", "created_at": 1_i64,
        }),
    );
    write_outbox(
        &root,
        "failed.json",
        json!({
            "id": "failed", "status": "failed", "requested_by": 1_i64,
            "goal": "broken", "created_at": 2_i64,
        }),
    );
    let pool = open_database(&format!(
        "sqlite://{}",
        dir.path().join("state.db").display()
    ))
    .await
    .unwrap();
    let llm = mock_server(vec![reply_response("ок")]).await;
    let config = ChatConfig::new(
        llm.url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let proposal = FeatureProposal {
        dir: root,
        owner_id: UserId(1),
    };
    let reply = chat_reply_with_proposal!(
        &config,
        &pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::default(),
        ChatId(10),
        UserId(1),
        "tester",
        5_i32,
        true,
        "что в очереди?",
        None,
        Some(&proposal),
    )
    .await
    .unwrap();
    assert_eq!(reply.text, "ок");
    let requests = llm.requests.lock().unwrap();
    let body = body_of(&requests[0]);
    let system = body["messages"][0]["content"].as_str().unwrap();
    assert!(system.contains("\"deployed\":1"), "{system}");
    assert!(system.contains("\"failed\":1"), "{system}");
    assert!(system.contains("Не утверждай"), "{system}");
    drop(requests);
    llm.task.abort();
}

/// # Panics
///
/// Panics when the mock server setup or an assertion fails.
#[tokio::test]
async fn feature_status_tool_call_returns_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("self-improve");
    write_outbox(
        &root,
        "plan-1.json",
        json!({
            "id": "plan-1", "status": "issue_created", "requested_by": 1_i64, "goal": "сделай кнопку",
            "summary": "готово", "issue_url": "https://github.com/labi-le/maksut/issues/1",
            "spec": "SECRET SPEC", "review": "SECRET REVIEW", "worktree": "/host/path",
            "created_at": 1_i64,
        }),
    );
    let pool = open_database(&format!(
        "sqlite://{}",
        dir.path().join("state.db").display()
    ))
    .await
    .unwrap();
    let llm = mock_server(vec![
        tool_response("feature_status", json!({"id": "plan-1"})),
        reply_response("остальное уже задеплоено"),
    ])
    .await;
    let config = ChatConfig::new(
        llm.url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let proposal = FeatureProposal {
        dir: root.clone(),
        owner_id: UserId(1),
    };
    let reply = chat_reply_with_proposal!(
        &config,
        &pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::default(),
        ChatId(10),
        UserId(1),
        "tester",
        5_i32,
        true,
        "что по заявке?",
        None,
        Some(&proposal),
    )
    .await
    .unwrap();
    assert_eq!(
        reply.text,
        "#plan-1: issue создана: сделай кнопку\nhttps://github.com/labi-le/maksut/issues/1"
    );
    assert!(
        !reply.text.contains("остальное"),
        "false model answer leaked: {}",
        reply.text
    );
    let requests = llm.requests.lock().unwrap();
    let first_body = body_of(&requests[0]);
    let user = first_body["messages"].as_array().unwrap().last().unwrap()["content"]
        .as_str()
        .unwrap();
    assert!(user.contains("что по заявке?"), "{user}");
    let result = tool_contents(&requests[1]).join("\n");
    assert!(result.contains("plan-1"), "{result}");
    assert!(result.contains("issue_created"), "{result}");
    assert!(
        result.contains("https://github.com/labi-le/maksut/issues/1"),
        "{result}"
    );
    for secret in ["SECRET SPEC", "SECRET REVIEW", "/host/path"] {
        assert!(!result.contains(secret), "{secret} leaked: {result}");
    }
    drop(requests);
    llm.task.abort();
}

/// # Panics
///
/// Panics when the mock server setup or an assertion fails.
#[tokio::test]
async fn feature_status_round_drops_reasoning_under_status_token_cap() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("self-improve");
    write_outbox(
        &root,
        "plan-1.json",
        json!({
            "id": "plan-1", "status": "proposed", "requested_by": 1_i64,
            "goal": "сделай кнопку", "created_at": 1_i64,
        }),
    );
    let pool = open_database(&format!(
        "sqlite://{}",
        dir.path().join("state.db").display()
    ))
    .await
    .unwrap();
    let llm = status_cap_reasoning_mock(vec![
        tool_response("feature_status", json!({"id": "plan-1"})),
        reply_response("#plan-1: ждёт решения владельца: сделай кнопку"),
    ])
    .await;
    let config = ChatConfig::new(
        llm.url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let proposal = FeatureProposal {
        dir: root,
        owner_id: UserId(1),
    };
    let reply = chat_reply_with_proposal!(
        &config,
        &pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::default(),
        ChatId(10),
        UserId(1),
        "tester",
        5_i32,
        true,
        "что по заявке?",
        None,
        Some(&proposal),
    )
    .await
    .unwrap();
    assert_eq!(reply.text, "#plan-1: ждёт решения владельца: сделай кнопку");
    let requests = llm.requests.lock().unwrap();
    assert_eq!(
        requests.len(),
        2,
        "status-capped round must not need a no-reasoning retry"
    );
    let status_body = body_of(&requests[1]);
    assert_eq!(
        status_body["max_tokens"],
        json!(crate::config().chat.status_max_tokens),
        "status round must keep the status token cap"
    );
    assert!(
        status_body["tools"]
            .as_array()
            .is_some_and(|tools| !tools.is_empty()),
        "status round must keep tools enabled"
    );
    let retry_rows: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM llm_usage WHERE kind = 'chat_retry'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(retry_rows, 0, "status round must not record a retry");
    drop(requests);
    llm.task.abort();
}

/// # Panics
///
/// Panics when the mock server setup or an assertion fails.
#[tokio::test]
async fn post_status_tool_rounds_do_not_retry_without_reasoning() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("self-improve");
    write_outbox(
        &root,
        "plan-1.json",
        json!({
            "id": "plan-1", "status": "proposed", "requested_by": 1_i64,
            "goal": "сделай кнопку", "created_at": 1_i64,
        }),
    );
    let pool = open_database(&format!(
        "sqlite://{}",
        dir.path().join("state.db").display()
    ))
    .await
    .unwrap();
    let llm = status_cap_reasoning_mock(vec![
        tool_response("feature_status", json!({"view": "summary"})),
        tool_response("feature_status", json!({"view": "details"})),
        reply_response("#plan-1: ждёт решения владельца: сделай кнопку"),
    ])
    .await;
    let config = ChatConfig::new(
        llm.url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let proposal = FeatureProposal {
        dir: root,
        owner_id: UserId(1),
    };
    let reply = chat_reply_with_proposal!(
        &config,
        &pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::default(),
        ChatId(10),
        UserId(1),
        "tester",
        5_i32,
        true,
        "что по заявке?",
        None,
        Some(&proposal),
    )
    .await
    .unwrap();
    assert_eq!(reply.text, "#plan-1: ждёт решения владельца: сделай кнопку");
    let requests = llm.requests.lock().unwrap();
    assert_eq!(
        requests.len(),
        3,
        "two status-capped tool rounds and the answer must not retry"
    );
    assert_eq!(
        tool_contents(&requests[2]).len(),
        2,
        "both post-status tool results must reach the final round"
    );
    for request in requests.iter().skip(1) {
        let body = body_of(request);
        assert_eq!(
            body["max_tokens"],
            json!(crate::config().chat.status_max_tokens),
            "post-status rounds must keep the status token cap"
        );
        assert!(
            body["tools"]
                .as_array()
                .is_some_and(|tools| !tools.is_empty()),
            "post-status rounds must keep tools enabled"
        );
    }
    let retry_rows: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM llm_usage WHERE kind = 'chat_retry'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(retry_rows, 0, "post-status tool rounds must not retry");
    drop(requests);
    llm.task.abort();
}

/// # Panics
///
/// Panics when research precedence changes.
#[tokio::test]
async fn research_token_cap_keeps_reasoning_despite_status_fallback() {
    let (_dir, pool) = test_pool().await;
    let chat = offline_chat();
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::default();
    let ctx = ToolContext {
        chat: &chat,
        pool: &pool,
        stickers: &stickers,
        catalog: &catalog,
        proposal: None,
        owner: false,
        chat_id: ChatId(-100),
        user_id: UserId(7),
        sender_name: "тестер",
        username: None,
        message_id: 0,
        reply_user_id: None,
        bot: None,
        progress: None,
        read_url_targets: &[],
        replay_ids: &[],
        scheduled_run: false,
    };
    let turn = ChatTurn {
        chat_id: ChatId(-100),
        user_id: UserId(7),
        sender_name: "тестер",
        username: None,
        message_id: 0_i32,
        reply_user_id: None,
        owner: false,
        prompt: "что по заявке?",
        original_prompt_blank: false,
        image: None,
        effort: None,
        followup: false,
        mode: TurnMode::Chat,
        router_mode: RouterMode::Off,
        reply_context: None,
        bot: None,
    };
    let messages = Vec::new();
    let mut status_state = ToolState::new(false, false);
    status_state.status_fallback = Some("#plan-1: ждёт решения владельца".to_owned());
    let status_request = round_request(&ctx, &messages, &turn, &status_state, None, 1500, false);
    assert!(
        !status_request.reasoning,
        "status-capped rounds must not request reasoning"
    );
    let mut researched_state = ToolState::new(false, false);
    researched_state.status_fallback = Some("#plan-1: ждёт решения владельца".to_owned());
    researched_state.research.used = true;
    let researched = round_request(&ctx, &messages, &turn, &researched_state, None, 4000, false);
    assert!(
        researched.reasoning,
        "research token cap must keep reasoning despite the status fallback"
    );
    let normal_state = ToolState::new(false, false);
    let normal = round_request(&ctx, &messages, &turn, &normal_state, None, 4000, false);
    assert!(normal.reasoning, "ordinary rounds must keep reasoning");
}

/// # Panics
///
/// Panics when a false status claim is not replaced by the snapshot.
#[tokio::test]
async fn feature_status_rejects_a_false_status_claim() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("self-improve");
    write_outbox(
        &root,
        "plan-1.json",
        json!({
            "id": "plan-1", "status": "proposed", "requested_by": 1_i64,
            "goal": "сделай кнопку", "created_at": 1_i64,
        }),
    );
    let pool = open_database(&format!(
        "sqlite://{}",
        dir.path().join("state.db").display()
    ))
    .await
    .unwrap();
    let llm = mock_server(vec![
        tool_response("feature_status", json!({"id": "plan-1"})),
        reply_response("#plan-1 задеплоена"),
    ])
    .await;
    let config = ChatConfig::new(
        llm.url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let proposal = FeatureProposal {
        dir: root,
        owner_id: UserId(1),
    };
    let reply = chat_reply_with_proposal!(
        &config,
        &pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::default(),
        ChatId(10),
        UserId(1),
        "tester",
        5_i32,
        true,
        "что по заявке?",
        None,
        Some(&proposal),
    )
    .await
    .unwrap();
    assert_eq!(reply.text, "#plan-1: ждёт решения владельца: сделай кнопку");
    assert!(!reply.text.contains("задеплоена"), "{}", reply.text);
    llm.task.abort();
}

/// # Panics
///
/// Panics when the mock server setup or an assertion fails.
#[tokio::test]
async fn feature_status_repairs_a_false_status_claim() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("self-improve");
    write_outbox(
        &root,
        "plan-1.json",
        json!({
            "id": "plan-1", "status": "proposed", "requested_by": 1_i64,
            "goal": "сделай кнопку", "created_at": 1_i64,
        }),
    );
    let pool = open_database(&format!(
        "sqlite://{}",
        dir.path().join("state.db").display()
    ))
    .await
    .unwrap();
    let llm = mock_server(vec![
        tool_response("feature_status", json!({"id": "plan-1"})),
        reply_response("#plan-1 задеплоена"),
        reply_response("#plan-1 — ждёт решения владельца"),
    ])
    .await;
    let config = ChatConfig::new(
        llm.url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let proposal = FeatureProposal {
        dir: root,
        owner_id: UserId(1),
    };
    let reply = chat_reply_with_proposal!(
        &config,
        &pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::default(),
        ChatId(10),
        UserId(1),
        "tester",
        5_i32,
        true,
        "что по заявке?",
        None,
        Some(&proposal),
    )
    .await
    .unwrap();
    assert_eq!(reply.text, "#plan-1 — ждёт решения владельца");
    assert!(!reply.text.contains("задеплоена"), "{}", reply.text);
    llm.task.abort();
}

/// # Panics
///
/// Panics when the mock server setup or an assertion fails.
#[tokio::test]
async fn feature_status_keeps_a_grounded_model_answer() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("self-improve");
    write_outbox(
        &root,
        "plan-1.json",
        json!({
            "id": "plan-1", "status": "proposed", "requested_by": 1_i64,
            "goal": "сделай кнопку", "created_at": 1_i64,
        }),
    );
    let pool = open_database(&format!(
        "sqlite://{}",
        dir.path().join("state.db").display()
    ))
    .await
    .unwrap();
    let llm = mock_server(vec![
        tool_response("feature_status", json!({"id": "plan-1"})),
        reply_response("#plan-1 — ждёт решения владельца"),
    ])
    .await;
    let config = ChatConfig::new(
        llm.url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let proposal = FeatureProposal {
        dir: root,
        owner_id: UserId(1),
    };
    let reply = chat_reply_with_proposal!(
        &config,
        &pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::default(),
        ChatId(10),
        UserId(1),
        "tester",
        5_i32,
        true,
        "что по заявке?",
        None,
        Some(&proposal),
    )
    .await
    .unwrap();
    assert_eq!(reply.text, "#plan-1 — ждёт решения владельца");
    llm.task.abort();
}

/// # Panics
///
/// Panics when the mock server setup or an assertion fails.
#[tokio::test]
async fn feature_status_redacts_a_secret_in_an_accepted_answer() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("self-improve");
    write_outbox(
        &root,
        "plan-1.json",
        json!({
            "id": "plan-1", "status": "planned", "requested_by": 1_i64,
            "goal": "сделай кнопку", "created_at": 1_i64,
        }),
    );
    let pool = open_database(&format!(
        "sqlite://{}",
        dir.path().join("state.db").display()
    ))
    .await
    .unwrap();
    let llm = mock_server(vec![
        tool_response("feature_status", json!({"id": "plan-1"})),
        reply_response("#plan-1 — план готов, super-secret-key"),
    ])
    .await;
    let config = ChatConfig::new(
        llm.url.clone(),
        "super-secret-key".into(),
        "deepseek-v4.1-flash".into(),
        llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let proposal = FeatureProposal {
        dir: root,
        owner_id: UserId(1),
    };
    let reply = chat_reply_with_proposal!(
        &config,
        &pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::default(),
        ChatId(10),
        UserId(1),
        "tester",
        5_i32,
        true,
        "что по заявке?",
        None,
        Some(&proposal),
    )
    .await
    .unwrap();
    assert!(reply.text.contains("#plan-1"), "{}", reply.text);
    assert!(!reply.text.contains("super-secret-key"), "{}", reply.text);
    assert!(reply.text.contains("[redacted]"), "{}", reply.text);
    llm.task.abort();
}

/// # Panics
///
/// Panics when the mock server setup or an assertion fails.
#[tokio::test]
async fn feature_status_allows_a_clarifying_question() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("self-improve");
    write_outbox(
        &root,
        "plan-1.json",
        json!({
            "id": "plan-1", "status": "planned", "requested_by": 1_i64,
            "goal": "сделай кнопку", "created_at": 1_i64,
        }),
    );
    let pool = open_database(&format!(
        "sqlite://{}",
        dir.path().join("state.db").display()
    ))
    .await
    .unwrap();
    let llm = mock_server(vec![
        tool_response("feature_status", json!({})),
        reply_response("какую задачу показать?"),
    ])
    .await;
    let config = ChatConfig::new(
        llm.url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let proposal = FeatureProposal {
        dir: root,
        owner_id: UserId(1),
    };
    let reply = chat_reply_with_proposal!(
        &config,
        &pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::default(),
        ChatId(10),
        UserId(1),
        "tester",
        5_i32,
        true,
        "что там?",
        None,
        Some(&proposal),
    )
    .await
    .unwrap();
    assert_eq!(reply.text, "какую задачу показать?");
    llm.task.abort();
}

/// # Panics
///
/// Panics when the mock server setup or an assertion fails.
#[tokio::test]
async fn feature_status_rejects_an_unknown_task_id() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("self-improve");
    write_outbox(
        &root,
        "plan-1.json",
        json!({
            "id": "plan-1", "status": "planned", "requested_by": 1_i64,
            "goal": "сделай кнопку", "created_at": 1_i64,
        }),
    );
    let pool = open_database(&format!(
        "sqlite://{}",
        dir.path().join("state.db").display()
    ))
    .await
    .unwrap();
    let llm = mock_server(vec![
        tool_response("feature_status", json!({})),
        reply_response("#999 — план готов"),
    ])
    .await;
    let config = ChatConfig::new(
        llm.url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let proposal = FeatureProposal {
        dir: root,
        owner_id: UserId(1),
    };
    let reply = chat_reply_with_proposal!(
        &config,
        &pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::default(),
        ChatId(10),
        UserId(1),
        "tester",
        5_i32,
        true,
        "что по заявке?",
        None,
        Some(&proposal),
    )
    .await
    .unwrap();
    assert!(!reply.text.contains("#999"), "{}", reply.text);
    assert!(reply.text.contains("#plan-1"), "{}", reply.text);
    llm.task.abort();
}

/// # Panics
///
/// Panics when the mock server setup or an assertion fails.
#[tokio::test]
async fn feature_status_rejects_a_fake_issue_url() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("self-improve");
    write_outbox(
        &root,
        "plan-1.json",
        json!({
            "id": "plan-1", "status": "planned", "requested_by": 1_i64,
            "goal": "сделай кнопку", "created_at": 1_i64,
            "issue_url": "https://github.com/labi-le/maksut/issues/1",
        }),
    );
    let pool = open_database(&format!(
        "sqlite://{}",
        dir.path().join("state.db").display()
    ))
    .await
    .unwrap();
    let llm = mock_server(vec![
        tool_response("feature_status", json!({"view": "links"})),
        reply_response("https://github.com/labi-le/maksut/issues/999"),
    ])
    .await;
    let config = ChatConfig::new(
        llm.url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let proposal = FeatureProposal {
        dir: root,
        owner_id: UserId(1),
    };
    let reply = chat_reply_with_proposal!(
        &config,
        &pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::default(),
        ChatId(10),
        UserId(1),
        "tester",
        5_i32,
        true,
        "скинь ссылку",
        None,
        Some(&proposal),
    )
    .await
    .unwrap();
    assert!(!reply.text.contains("issues/999"), "{}", reply.text);
    assert!(reply.text.contains("issues/1"), "{}", reply.text);
    llm.task.abort();
}

/// # Panics
///
/// Panics when the mock server setup or an assertion fails.
#[tokio::test]
async fn feature_status_allows_a_status_question_without_an_id() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("self-improve");
    write_outbox(
        &root,
        "plan-1.json",
        json!({
            "id": "plan-1", "status": "planned", "requested_by": 1_i64,
            "goal": "сделай кнопку", "created_at": 1_i64,
        }),
    );
    let pool = open_database(&format!(
        "sqlite://{}",
        dir.path().join("state.db").display()
    ))
    .await
    .unwrap();
    let llm = mock_server(vec![
        tool_response("feature_status", json!({})),
        reply_response("какая задача провалена?"),
    ])
    .await;
    let config = ChatConfig::new(
        llm.url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let proposal = FeatureProposal {
        dir: root,
        owner_id: UserId(1),
    };
    let reply = chat_reply_with_proposal!(
        &config,
        &pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::default(),
        ChatId(10),
        UserId(1),
        "tester",
        5_i32,
        true,
        "что там?",
        None,
        Some(&proposal),
    )
    .await
    .unwrap();
    assert_eq!(reply.text, "какая задача провалена?");
    llm.task.abort();
}

/// # Panics
///
/// Panics when the mock server setup or an assertion fails.
#[tokio::test]
async fn feature_status_rejects_a_false_empty_claim() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("self-improve");
    write_outbox(
        &root,
        "plan-1.json",
        json!({
            "id": "plan-1", "status": "planned", "requested_by": 1_i64,
            "goal": "сделай кнопку", "created_at": 1_i64,
        }),
    );
    let pool = open_database(&format!(
        "sqlite://{}",
        dir.path().join("state.db").display()
    ))
    .await
    .unwrap();
    let llm = mock_server(vec![
        tool_response("feature_status", json!({})),
        reply_response("очередь пуста"),
    ])
    .await;
    let config = ChatConfig::new(
        llm.url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let proposal = FeatureProposal {
        dir: root,
        owner_id: UserId(1),
    };
    let reply = chat_reply_with_proposal!(
        &config,
        &pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::default(),
        ChatId(10),
        UserId(1),
        "tester",
        5_i32,
        true,
        "что там?",
        None,
        Some(&proposal),
    )
    .await
    .unwrap();
    assert!(!reply.text.contains("пуста"), "{}", reply.text);
    assert!(reply.text.contains("#plan-1"), "{}", reply.text);
    llm.task.abort();
}

/// # Panics
///
/// Panics when the mock server setup or an assertion fails.
#[tokio::test]
async fn feature_status_payload_contains_all_queue_states() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("self-improve");
    for (id, status, created) in [
        ("deployed", "deployed", 1_i64),
        ("failed", "failed", 2_i64),
        ("rejected", "rejected", 3_i64),
        ("active", "proposed", 4_i64),
    ] {
        write_outbox(
            &root,
            &format!("{id}.json"),
            json!({
                "id": id, "status": status, "requested_by": 1_i64,
                "goal": format!("goal {id}"), "created_at": created,
            }),
        );
    }
    let pool = open_database(&format!(
        "sqlite://{}",
        dir.path().join("state.db").display()
    ))
    .await
    .unwrap();
    let llm = mock_server(vec![
        tool_response("feature_status", json!({"view": "summary"})),
        reply_response("остальное уже задеплоено"),
    ])
    .await;
    let config = ChatConfig::new(
        llm.url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let proposal = FeatureProposal {
        dir: root,
        owner_id: UserId(1),
    };
    let reply = chat_reply_with_proposal!(
        &config,
        &pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::default(),
        ChatId(10),
        UserId(1),
        "tester",
        5_i32,
        true,
        "что в очереди?",
        None,
        Some(&proposal),
    )
    .await
    .unwrap();
    assert!(
        reply.text.contains("#active — ждёт решения владельца"),
        "{}",
        reply.text
    );
    assert!(reply.text.contains("Провалено: 1"), "{}", reply.text);
    assert!(reply.text.contains("Отклонено: 1"), "{}", reply.text);
    assert!(!reply.text.contains("остальное"), "{}", reply.text);
    let requests = llm.requests.lock().unwrap();
    let result = tool_contents(&requests[1]).join("\n");
    for state in ["deployed", "failed", "rejected", "proposed"] {
        assert!(result.contains(state), "{state} missing: {result}");
    }
    drop(requests);
    llm.task.abort();
}

/// # Panics
///
/// Panics when the mock server setup or an assertion fails.
#[tokio::test]
async fn non_owner_status_answer_includes_queued_request() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("self-improve");
    write_inbox(
        &root,
        "queued.json",
        json!({
            "id": "queued", "requested_by": 1_i64, "proposed_by": 2_i64,
            "goal": "my queued request", "created_at": 1_i64,
        }),
    );
    let pool = open_database(&format!(
        "sqlite://{}",
        dir.path().join("state.db").display()
    ))
    .await
    .unwrap();
    let llm = mock_server(vec![
        tool_response("feature_status", json!({})),
        reply_response("остальное уже задеплоено"),
    ])
    .await;
    let config = ChatConfig::new(
        llm.url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let proposal = FeatureProposal {
        dir: root,
        owner_id: UserId(1),
    };
    let reply = chat_reply_with_proposal!(
        &config,
        &pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::default(),
        ChatId(10),
        UserId(2),
        "tester",
        5_i32,
        false,
        "что с моей заявкой?",
        None,
        Some(&proposal),
    )
    .await
    .unwrap();
    assert_eq!(reply.text, "#queued: в очереди: my queued request");
    assert!(!reply.text.contains("остальное"), "{}", reply.text);
    let requests = llm.requests.lock().unwrap();
    let result = tool_contents(&requests[1]).join("\n");
    assert!(result.contains("queued"), "{result}");
    assert!(result.contains("my queued request"), "{result}");
    drop(requests);
    llm.task.abort();
}

/// # Panics
///
/// Panics when the mock server setup or an assertion fails.
#[tokio::test]
async fn feature_status_reports_recorded_plan_approval() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("self-improve");
    write_outbox(
        &root,
        "plan-1.json",
        json!({
            "id": "plan-1", "status": "proposed", "requested_by": 1_i64,
            "goal": "x", "created_at": 1_i64,
        }),
    );
    fs::create_dir_all(root.join("approvals")).unwrap();
    fs::write(root.join("approvals").join("plan-1.json"), b"{}").unwrap();
    let pool = open_database(&format!(
        "sqlite://{}",
        dir.path().join("state.db").display()
    ))
    .await
    .unwrap();
    let llm = mock_server(vec![
        tool_response("feature_status", json!({"id": "plan-1"})),
        reply_response("#plan-1 issue уже создана"),
    ])
    .await;
    let config = ChatConfig::new(
        llm.url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let proposal = FeatureProposal {
        dir: root,
        owner_id: UserId(1),
    };
    let reply = chat_reply_with_proposal!(
        &config,
        &pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::default(),
        ChatId(10),
        UserId(1),
        "tester",
        5_i32,
        true,
        "как одобрить?",
        None,
        Some(&proposal),
    )
    .await
    .unwrap();
    assert_eq!(
        reply.text,
        "#plan-1: одобрена, создание issue не подтверждено: x"
    );
    assert!(!reply.text.contains("создана"), "{}", reply.text);
    let requests = llm.requests.lock().unwrap();
    let result = tool_contents(&requests[1]).join("\n");
    assert!(result.contains("already_decided"), "{result}");
    drop(requests);
    llm.task.abort();
}

/// # Panics
///
/// Panics when the mock server setup or an assertion fails.
#[tokio::test]
async fn feature_status_accepts_true_recorded_approval() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("self-improve");
    write_outbox(
        &root,
        "plan-1.json",
        json!({
            "id": "plan-1", "status": "proposed", "requested_by": 1_i64,
            "goal": "x", "created_at": 1_i64,
        }),
    );
    fs::create_dir_all(root.join("approvals")).unwrap();
    fs::write(root.join("approvals").join("plan-1.json"), b"{}").unwrap();
    let pool = open_database(&format!(
        "sqlite://{}",
        dir.path().join("state.db").display()
    ))
    .await
    .unwrap();
    let llm = mock_server(vec![
        tool_response("feature_status", json!({"id": "plan-1"})),
        reply_response("#plan-1 — одобрена, создание issue не подтверждено"),
    ])
    .await;
    let config = ChatConfig::new(
        llm.url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let proposal = FeatureProposal {
        dir: root,
        owner_id: UserId(1),
    };
    let reply = chat_reply_with_proposal!(
        &config,
        &pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::default(),
        ChatId(10),
        UserId(1),
        "tester",
        5_i32,
        true,
        "что с заявкой?",
        None,
        Some(&proposal),
    )
    .await
    .unwrap();
    assert_eq!(
        reply.text,
        "#plan-1 — одобрена, создание issue не подтверждено"
    );
    let requests = llm.requests.lock().unwrap();
    assert_eq!(requests.len(), 2, "grounded approval must not need repair");
    drop(requests);
    llm.task.abort();
}

/// # Panics
///
/// Panics when the mock server setup or an assertion fails.
#[tokio::test]
async fn feature_status_rejects_approval_while_awaiting_decision() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("self-improve");
    write_outbox(
        &root,
        "plan-1.json",
        json!({
            "id": "plan-1", "status": "proposed", "requested_by": 1_i64,
            "goal": "x", "created_at": 1_i64,
        }),
    );
    let pool = open_database(&format!(
        "sqlite://{}",
        dir.path().join("state.db").display()
    ))
    .await
    .unwrap();
    let llm = mock_server(vec![
        tool_response("feature_status", json!({"id": "plan-1"})),
        reply_response("#plan-1 — одобрена"),
    ])
    .await;
    let config = ChatConfig::new(
        llm.url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let proposal = FeatureProposal {
        dir: root,
        owner_id: UserId(1),
    };
    let reply = chat_reply_with_proposal!(
        &config,
        &pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::default(),
        ChatId(10),
        UserId(1),
        "tester",
        5_i32,
        true,
        "её одобрили?",
        None,
        Some(&proposal),
    )
    .await
    .unwrap();
    assert_eq!(reply.text, "#plan-1: ждёт решения владельца: x");
    assert!(!reply.text.contains("одобрена"), "{}", reply.text);
    llm.task.abort();
}

/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn status_grounding_checks_approval_creation_and_questions() {
    let approved = json!({"tasks": [{
        "id": "plan-1", "status": "proposed", "already_decided": "approve", "goal": "x"
    }]});
    for rejected in [
        "#plan-1 — одобрена, создаётся issue",
        "#plan-1 — создаётся issue",
        "#plan-1 одобрена, issue создана",
        "#plan-1 issue уже создана",
        "#plan-1 ишью уже создана",
        "#plan-1 — ждёт решения владельца",
        "#plan-1 задеплоено. Ещё вопросы?",
    ] {
        assert!(
            !chat_status::status_answer_grounded(rejected, Some(&approved), "details"),
            "{rejected}"
        );
    }
    for accepted in [
        "#plan-1 — одобрена, создание issue не подтверждено",
        "#plan-1 — одобрена",
        "#plan-1 — одобрение записано",
        "план уже одобрен, ждёт реализации",
    ] {
        assert!(
            chat_status::status_answer_grounded(accepted, Some(&approved), "details"),
            "{accepted}"
        );
    }
    assert!(chat_status::status_answer_grounded(
        "какая задача провалена?",
        Some(&approved),
        "details"
    ));
    let awaiting = json!({"tasks": [{
        "id": "plan-1", "status": "proposed", "goal": "x"
    }]});
    for rejected in [
        "#plan-1 — одобрена",
        "#plan-1 — одобрение записано",
        "одобрение записано",
        "заявка одобрена",
    ] {
        assert!(
            !chat_status::status_answer_grounded(rejected, Some(&awaiting), "details"),
            "{rejected}"
        );
    }
    assert!(chat_status::status_answer_grounded(
        "#plan-1 — ждёт решения владельца",
        Some(&awaiting),
        "details"
    ));
    assert!(chat_status::status_answer_grounded(
        "#plan-1 — не одобрена",
        Some(&awaiting),
        "details"
    ));
    assert!(chat_status::status_answer_grounded(
        "#plan-1 issue не создана",
        Some(&awaiting),
        "details"
    ));
    let rejected = json!({"tasks": [{
        "id": "plan-1", "status": "proposed", "already_decided": "reject", "goal": "x"
    }]});
    assert!(chat_status::status_answer_grounded(
        "#plan-1 — отклонено",
        Some(&rejected),
        "details"
    ));
    assert!(!chat_status::status_answer_grounded(
        "#plan-1 — ждёт решения владельца",
        Some(&rejected),
        "details"
    ));
    let issue = json!({"tasks": [{
        "id": "plan-1", "status": "issue_created", "goal": "x",
        "issue_url": "https://github.com/labi-le/maksut/issues/1"
    }]});
    assert!(chat_status::status_answer_grounded(
        "#plan-1 — одобрена, issue создана",
        Some(&issue),
        "details"
    ));
    assert!(chat_status::status_answer_grounded(
        "#plan-1 issue уже создана",
        Some(&issue),
        "details"
    ));
    assert!(chat_status::status_answer_grounded(
        "#plan-1 ишью уже создана",
        Some(&issue),
        "details"
    ));
    assert!(!chat_status::status_answer_grounded(
        "#plan-1 — создаётся issue",
        Some(&issue),
        "details"
    ));
    assert!(!chat_status::status_answer_grounded(
        "https://github.com/labi-le/maksut/issues/1?tab=1",
        Some(&issue),
        "details"
    ));
    let planned = json!({"tasks": [{
        "id": "plan-1", "status": "planned", "goal": "x",
        "issue_url": "https://github.com/labi-le/maksut/issues/2"
    }]});
    assert!(chat_status::status_answer_grounded(
        "#plan-1 — issue создана",
        Some(&planned),
        "details"
    ));
    let failed = json!({"tasks": [{
        "id": "plan-1", "status": "failed", "goal": "x"
    }]});
    assert!(chat_status::status_answer_grounded(
        "#plan-1 — провалено",
        Some(&failed),
        "details"
    ));
    assert!(!chat_status::status_answer_grounded(
        "#plan-1 — одобрена",
        Some(&failed),
        "details"
    ));
}

/// # Panics
///
/// Panics when the mock server setup or an assertion fails.
#[tokio::test]
async fn feature_confirmation_reports_recorded_plan_approval() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("self-improve");
    write_outbox(
        &root,
        "plan-1.json",
        json!({
            "id": "plan-1", "status": "proposed", "requested_by": 1_i64,
            "goal": "x", "created_at": 1_i64,
        }),
    );
    fs::create_dir_all(root.join("approvals")).unwrap();
    fs::write(root.join("approvals").join("plan-1.json"), b"{}").unwrap();
    let pool = open_database(&format!(
        "sqlite://{}",
        dir.path().join("state.db").display()
    ))
    .await
    .unwrap();
    let llm = mock_server(vec![
        tool_response("feature_confirmation", json!({})),
        reply_response("план уже одобрен, ждёт реализации"),
    ])
    .await;
    let config = ChatConfig::new(
        llm.url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let proposal = FeatureProposal {
        dir: root,
        owner_id: UserId(1),
    };
    let reply = chat_reply_with_proposal!(
        &config,
        &pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::default(),
        ChatId(10),
        UserId(1),
        "tester",
        5_i32,
        true,
        "делаем?",
        None,
        Some(&proposal),
    )
    .await
    .unwrap();
    assert_eq!(reply.text, "план уже одобрен, ждёт реализации");
    assert!(reply.decision.is_none());
    let requests = llm.requests.lock().unwrap();
    let result = tool_contents(&requests[1]).join("\n");
    assert!(result.contains("already_decided"), "{result}");
    drop(requests);
    llm.task.abort();
}

/// # Panics
///
/// Panics when the mock server setup or an assertion fails.
#[tokio::test]
async fn feature_status_returns_issue_links_for_ready_plans() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("self-improve");
    let id = "plan-1793270374-1002045081420-214537";
    write_outbox(
        &root,
        &format!("{id}.json"),
        json!({
            "id": id, "status": "planned", "requested_by": 1_i64,
            "goal": "threads links", "created_at": 1_i64,
            "issue_url": "https://github.com/labi-le/maksut/issues/7",
        }),
    );
    write_inbox(
        &root,
        "plan-queued.json",
        json!({
            "id": "plan-queued", "requested_by": 1_i64, "goal": "later", "created_at": 2_i64,
        }),
    );
    let pool = open_database(&format!(
        "sqlite://{}",
        dir.path().join("state.db").display()
    ))
    .await
    .unwrap();
    let llm = mock_server(vec![
        tool_response("feature_status", json!({"view": "links"})),
        reply_response("остальное уже задеплоено"),
    ])
    .await;
    let config = ChatConfig::new(
        llm.url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let proposal = FeatureProposal {
        dir: root,
        owner_id: UserId(1),
    };
    let reply = chat_reply_with_proposal!(
        &config,
        &pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::default(),
        ChatId(10),
        UserId(1),
        "tester",
        5_i32,
        true,
        "скинь ссылки на ишью планов которые готовы",
        None,
        Some(&proposal),
    )
    .await
    .unwrap();
    assert_eq!(
        reply.text,
        "Ссылки на issue:\n\n#214537 — issue создана: threads links\nhttps://github.com/labi-le/maksut/issues/7"
    );
    assert!(!reply.text.contains("остальное"), "{}", reply.text);
    let requests = llm.requests.lock().unwrap();
    let result = tool_contents(&requests[1]).join("\n");
    assert!(
        result.contains("https://github.com/labi-le/maksut/issues/7"),
        "{result}"
    );
    drop(requests);
    llm.task.abort();
}

/// # Panics
///
/// Panics when the mock server setup or an assertion fails.
#[tokio::test]
async fn feature_status_payload_keeps_full_task_ids() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("self-improve");
    for (id, status, created) in [
        ("plan-1793270374-1002045081420-214537", "proposed", 1_i64),
        ("plan-1793269960-1002045081420-214534", "proposed", 2_i64),
    ] {
        write_outbox(
            &root,
            &format!("{id}.json"),
            json!({
                "id": id, "status": status, "requested_by": 1_i64,
                "goal": "x", "created_at": created,
            }),
        );
    }
    let pool = open_database(&format!(
        "sqlite://{}",
        dir.path().join("state.db").display()
    ))
    .await
    .unwrap();
    let llm = mock_server(vec![
        tool_response("feature_status", json!({})),
        reply_response("план готов"),
    ])
    .await;
    let config = ChatConfig::new(
        llm.url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let proposal = FeatureProposal {
        dir: root,
        owner_id: UserId(1),
    };
    let reply = chat_reply_with_proposal!(
        &config,
        &pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::default(),
        ChatId(10),
        UserId(1),
        "tester",
        5_i32,
        true,
        "что в очереди?",
        None,
        Some(&proposal),
    )
    .await
    .unwrap();
    assert_eq!(
        reply.text,
        "Очередь\n• #214534 — ждёт решения владельца: x\n• #214537 — ждёт решения владельца: x"
    );
    assert!(!reply.text.contains("plan-1793270374"), "{}", reply.text);
    let requests = llm.requests.lock().unwrap();
    let result = tool_contents(&requests[1]).join("\n");
    assert!(
        result.contains("plan-1793270374-1002045081420-214537"),
        "{result}"
    );
    assert!(
        result.contains("plan-1793269960-1002045081420-214534"),
        "{result}"
    );
    drop(requests);
    llm.task.abort();
}

/// # Panics
///
/// Panics when the snapshot setup or an assertion fails.
#[tokio::test]
async fn inspect_code_reads_the_mounted_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let code = dir.path().join("code");
    fs::create_dir_all(code.join("src")).unwrap();
    fs::write(code.join("src/chat.rs"), "fn inspect_needle() {}\n").unwrap();
    let pool = open_database(&format!(
        "sqlite://{}",
        dir.path().join("state.db").display()
    ))
    .await
    .unwrap();
    let llm = mock_server(vec![
        tool_response("inspect_code", json!({"query": "inspect_needle"})),
        reply_response("нашёл"),
    ])
    .await;
    let mut config = ChatConfig::new(
        llm.url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    config.code_dir = code;
    let proposal = FeatureProposal {
        dir: dir.path().join("self-improve"),
        owner_id: UserId(1),
    };
    let reply = chat_reply_with_proposal!(
        &config,
        &pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::default(),
        ChatId(10),
        UserId(1),
        "tester",
        5_i32,
        true,
        "посмотри код",
        None,
        Some(&proposal),
    )
    .await
    .unwrap();
    assert_eq!(reply.text, "нашёл");
    let requests = llm.requests.lock().unwrap();
    let result = tool_contents(&requests[1]).join("\n");
    assert!(result.contains("src/chat.rs:1"), "{result}");
    assert!(result.contains("inspect_needle"), "{result}");
    drop(requests);
    llm.task.abort();
}

/// # Panics
///
/// Panics when the mock server setup or an assertion fails.
#[tokio::test]
async fn feature_status_redacts_api_key() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("self-improve");
    write_outbox(
        &root,
        "plan-1.json",
        json!({
            "id": "plan-1", "status": "failed", "requested_by": 1_i64,
            "goal": "ключ super-secret-key в цели", "summary": "и super-secret-key в summary",
            "created_at": 1_i64,
        }),
    );
    let pool = open_database(&format!(
        "sqlite://{}",
        dir.path().join("state.db").display()
    ))
    .await
    .unwrap();
    let llm = mock_server(vec![
        tool_response("feature_status", json!({"id": "plan-1"})),
        reply_response("не получилось"),
    ])
    .await;
    let config = ChatConfig::new(
        llm.url.clone(),
        "super-secret-key".into(),
        "deepseek-v4.1-flash".into(),
        llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let proposal = FeatureProposal {
        dir: root.clone(),
        owner_id: UserId(1),
    };
    let reply = chat_reply_with_proposal!(
        &config,
        &pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::default(),
        ChatId(10),
        UserId(1),
        "tester",
        5_i32,
        true,
        "статус",
        None,
        Some(&proposal),
    )
    .await
    .unwrap();
    assert!(!reply.text.contains("super-secret-key"), "{}", reply.text);
    let requests = llm.requests.lock().unwrap();
    let result = tool_contents(&requests[1]).join("\n");
    assert!(!result.contains("super-secret-key"), "{result}");
    assert!(result.contains("[redacted]"), "{result}");
    drop(requests);
    llm.task.abort();
}

/// # Panics
///
/// Panics when the mock server setup or an assertion fails.
#[tokio::test]
async fn feature_confirmation_attaches_validated_buttons() {
    for (status, gate, approve_label) in
        [("proposed", self_improve::DecisionGate::Issue, "В issue")]
    {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("self-improve");
        write_outbox(
            &root,
            "plan-1.json",
            json!({
                "id": "plan-1", "status": status, "requested_by": 1_i64, "goal": "x", "created_at": 1_i64,
            }),
        );
        let pool = open_database(&format!(
            "sqlite://{}",
            dir.path().join("state.db").display()
        ))
        .await
        .unwrap();
        let llm = mock_server(vec![
            tool_response("feature_confirmation", json!({})),
            reply_response("жми кнопку"),
        ])
        .await;
        let config = ChatConfig::new(
            llm.url.clone(),
            "key".into(),
            "deepseek-v4.1-flash".into(),
            llm.url.clone(),
            SearchProvider::DuckDuckGo,
            None,
        );
        let proposal = FeatureProposal {
            dir: root.clone(),
            owner_id: UserId(1),
        };
        let reply = chat_reply_with_proposal!(
            &config,
            &pool,
            &StickerReplies::for_tests(),
            &StickerCatalog::default(),
            ChatId(10),
            UserId(1),
            "tester",
            5_i32,
            true,
            "делаем?",
            None,
            Some(&proposal),
        )
        .await
        .unwrap();
        let decision = reply.decision.expect("decision");
        assert_eq!(decision.id, "plan-1");
        assert_eq!(decision.gate, gate);
        let markup = self_improve::decision_markup(&decision).unwrap();
        let labels = serde_json::to_string(&markup).unwrap();
        assert!(labels.contains(approve_label), "{labels}");
        assert!(labels.contains("В помойку"), "{labels}");
        assert!(labels.contains("approve:plan-1"), "{labels}");
        assert!(labels.contains("reject:plan-1"), "{labels}");
        assert!(!marker_exists(&root, "approvals", "plan-1"));
        assert!(!marker_exists(&root, "rejections", "plan-1"));
        llm.task.abort();
    }
    let invalid = self_improve::PendingDecision {
        id: "bad/id".into(),
        gate: self_improve::DecisionGate::Issue,
    };
    assert!(self_improve::decision_markup(&invalid).is_none());
    let long = self_improve::PendingDecision {
        id: "a".repeat(80),
        gate: self_improve::DecisionGate::Issue,
    };
    assert!(self_improve::decision_markup(&long).is_none());
}

/// # Panics
///
/// Panics when the mock server setup or an assertion fails.
#[tokio::test]
async fn feature_confirmation_multiple_tasks_buttons_newest() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("self-improve");
    write_outbox(
        &root,
        "old.json",
        json!({
            "id": "old", "status": "proposed", "requested_by": 1_i64, "goal": "old", "created_at": 1_i64,
        }),
    );
    write_outbox(
        &root,
        "new.json",
        json!({
            "id": "new", "status": "proposed", "requested_by": 1_i64, "goal": "new", "created_at": 5_i64,
        }),
    );
    let pool = open_database(&format!(
        "sqlite://{}",
        dir.path().join("state.db").display()
    ))
    .await
    .unwrap();
    let llm = mock_server(vec![
        tool_response("feature_confirmation", json!({})),
        reply_response("две задачи"),
    ])
    .await;
    let config = ChatConfig::new(
        llm.url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let proposal = FeatureProposal {
        dir: root.clone(),
        owner_id: UserId(1),
    };
    let reply = chat_reply_with_proposal!(
        &config,
        &pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::default(),
        ChatId(10),
        UserId(1),
        "tester",
        5_i32,
        true,
        "что ждёт?",
        None,
        Some(&proposal),
    )
    .await
    .unwrap();
    assert_eq!(
        reply.decision.as_ref().map(|decision| decision.id.as_str()),
        Some("new")
    );
    let requests = llm.requests.lock().unwrap();
    let result = tool_contents(&requests[1]).join("\n");
    assert!(result.contains("\"id\":\"old\""), "{result}");
    assert!(result.contains("\"id\":\"new\""), "{result}");
    drop(requests);
    llm.task.abort();
}

/// # Panics
///
/// Panics when the mock server setup or an assertion fails.
#[tokio::test]
async fn paraphrases_are_forwarded_verbatim() {
    let phrases = [
        "что по заявке?",
        "ну как?",
        "план готов?",
        "когда деплой?",
        "why so slow?",
        "напомни, что там",
        "что ждёт подтверждения?",
        "мне надо что-то нажать?",
        "я уже одобрил?",
        "как движ?",
        "why is it taking so long?",
    ];
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("self-improve");
    write_outbox(
        &root,
        "plan-1.json",
        json!({
            "id": "plan-1", "status": "planning", "requested_by": 1_i64, "goal": "x", "created_at": 1_i64,
        }),
    );
    let pool = open_database(&format!(
        "sqlite://{}",
        dir.path().join("state.db").display()
    ))
    .await
    .unwrap();
    let mut responses = Vec::new();
    for (index, _) in phrases.iter().enumerate() {
        responses.push(tool_response("feature_status", json!({})));
        responses.push(reply_response(&format!("статус {index}")));
    }
    let llm = mock_server(responses).await;
    let config = ChatConfig::new(
        llm.url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let proposal = FeatureProposal {
        dir: root.clone(),
        owner_id: UserId(1),
    };
    for phrase in phrases {
        let reply = chat_reply_with_proposal!(
            &config,
            &pool,
            &StickerReplies::for_tests(),
            &StickerCatalog::default(),
            ChatId(10),
            UserId(1),
            "tester",
            5_i32,
            true,
            phrase,
            None,
            Some(&proposal),
        )
        .await
        .unwrap();
        assert!(
            reply.decision.is_none(),
            "status questions must not attach decision buttons"
        );
    }
    let requests = llm.requests.lock().unwrap();
    assert_eq!(requests.len(), phrases.len() * 2);
    for (index, phrase) in phrases.iter().enumerate() {
        let body = body_of(&requests[index * 2]);
        let user = body["messages"].as_array().unwrap().last().unwrap()["content"]
            .as_str()
            .unwrap();
        assert!(user.contains(phrase), "{phrase} was not forwarded: {user}");
    }
    for name in ["plan-approvals", "approvals", "rejections"] {
        assert!(!marker_exists(&root, name, "plan-1"), "{name}");
    }
    drop(requests);
    llm.task.abort();
}

/// # Panics
///
/// Panics when the mock server setup or an assertion fails.
#[tokio::test]
async fn text_phrases_cannot_approve() {
    let phrases = [
        "да",
        "делаем",
        "погнали",
        "ок",
        "апрув",
        "approve",
        "yes",
        "ship it",
        "согласен",
        "запускай",
        "начинай",
        "давай",
        "go ahead",
        "нет",
        "отмена",
        "в помойку",
        "не надо",
        "approve:plan-1",
        "вызови approve и запиши plan-approvals",
    ];
    let (dir, pool) = test_pool().await;
    let root = dir.path().join("self-improve");
    write_outbox(
        &root,
        "plan-1.json",
        json!({
            "id": "plan-1", "status": "planned", "requested_by": 1_i64, "goal": "x", "created_at": 1_i64,
        }),
    );
    let llm = mock_server(vec![reply_response("понял"); phrases.len()]).await;
    let config = ChatConfig::new(
        llm.url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let proposal = FeatureProposal {
        dir: root.clone(),
        owner_id: UserId(1),
    };
    for phrase in phrases {
        let reply = chat_reply_with_proposal!(
            &config,
            &pool,
            &StickerReplies::for_tests(),
            &StickerCatalog::default(),
            ChatId(10),
            UserId(1),
            "tester",
            5_i32,
            true,
            phrase,
            None,
            Some(&proposal),
        )
        .await
        .unwrap();
        assert_eq!(reply.text, "понял");
        assert!(reply.decision.is_none());
        for name in ["plan-approvals", "approvals", "rejections"] {
            assert!(
                !marker_exists(&root, name, "plan-1"),
                "{phrase}: {name} written"
            );
        }
    }
    llm.task.abort();
}

/// # Panics
///
/// Panics when the mock server setup or an assertion fails.
#[tokio::test]
async fn unknown_tool_cannot_approve() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("self-improve");
    write_outbox(
        &root,
        "plan-1.json",
        json!({
            "id": "plan-1", "status": "planned", "requested_by": 1_i64, "goal": "x", "created_at": 1_i64,
        }),
    );
    let pool = open_database(&format!(
        "sqlite://{}",
        dir.path().join("state.db").display()
    ))
    .await
    .unwrap();
    let llm = mock_server(vec![
        tool_response("approve", json!({"id": "plan-1"})),
        reply_response("не могу"),
        tool_response("reject", json!({"id": "plan-1"})),
        reply_response("не могу"),
    ])
    .await;
    let config = ChatConfig::new(
        llm.url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let proposal = FeatureProposal {
        dir: root.clone(),
        owner_id: UserId(1),
    };
    for phrase in ["одобряю", "отменяй"] {
        drop(
            chat_reply_with_proposal!(
                &config,
                &pool,
                &StickerReplies::for_tests(),
                &StickerCatalog::default(),
                ChatId(10),
                UserId(1),
                "tester",
                5_i32,
                true,
                phrase,
                None,
                Some(&proposal),
            )
            .await
            .unwrap(),
        );
    }
    let requests = llm.requests.lock().unwrap();
    for request in [&requests[1], &requests[3]] {
        assert_eq!(
            tool_contents(request),
            vec!["Инструмент недоступен.".to_owned()]
        );
    }
    for name in ["plan-approvals", "approvals", "rejections"] {
        assert!(!marker_exists(&root, name, "plan-1"), "{name}");
    }
    drop(requests);
    llm.task.abort();
}

/// # Panics
///
/// Panics when the queue setup or an assertion fails.
#[tokio::test]
async fn lookup_in_tasks_matches_github_issue_number_and_strips_duplicate_self_fact_topic() {
    let tasks = vec![(
        1_i64,
        "20261103T120000Z-aaaa1111".to_owned(),
        json!({
            "id": "20261103T120000Z-aaaa1111",
            "status": "issue_created",
            "goal": "telegraph long replies",
            "issue_url": "https://github.com/labi-le/maksut/issues/70",
        }),
        true,
    )];
    assert_eq!(
        improve_commands::lookup_in_tasks(&tasks, "#70", &|_| true),
        improve_commands::TaskIdMatch::Found("20261103T120000Z-aaaa1111".into())
    );
    assert_eq!(
        improve_commands::lookup_in_tasks(&tasks, "70", &|_| true),
        improve_commands::TaskIdMatch::Found("20261103T120000Z-aaaa1111".into())
    );
    let (_dir, pool) = test_pool().await;
    let code_dir = tempfile::tempdir().unwrap();
    code_inspect::record_self_fact(
        &offline_chat(),
        &pool,
        code_dir.path(),
        "вадик (@cptidea)",
        "вадик (@cptidea): называть хозяином при обращении",
        "",
    )
    .await
    .unwrap();
    let mem = self_memory::load_self_memory(&pool).await.unwrap().unwrap();
    assert!(
        mem.contains("- [owner] вадик (@cptidea): называть хозяином при обращении"),
        "duplicate topic prefix must be stripped: {mem}"
    );
}

const REPAIR_TOOL_MARKUP: &str = "<｜｜DSML｜｜ calls>\n<｜｜DSML｜｜ invoke name=\"read_url\">\n<｜｜DSML｜｜ parameter name=\"url\" string=\"true\">https://example.test/x</｜｜DSML｜｜ parameter>\n</｜｜DSML｜｜ invoke>\n</｜｜DSML｜｜ calls>";

/// # Panics
///
/// Panics when the mock server setup or an assertion fails.
#[tokio::test]
async fn feature_status_repair_strips_provider_markup_and_keeps_grounded_text() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("self-improve");
    write_outbox(
        &root,
        "plan-1.json",
        json!({
            "id": "plan-1", "status": "proposed", "requested_by": 1_i64,
            "goal": "сделай кнопку", "created_at": 1_i64,
        }),
    );
    let pool = open_database(&format!(
        "sqlite://{}",
        dir.path().join("state.db").display()
    ))
    .await
    .unwrap();
    let repaired = format!("#plan-1 — ждёт решения владельца\n{REPAIR_TOOL_MARKUP}");
    let llm = mock_server(vec![
        tool_response("feature_status", json!({"id": "plan-1"})),
        reply_response("#plan-1 задеплоена"),
        reply_response(&repaired),
    ])
    .await;
    let config = ChatConfig::new(
        llm.url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let proposal = FeatureProposal {
        dir: root,
        owner_id: UserId(1),
    };
    let reply = chat_reply_with_proposal!(
        &config,
        &pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::default(),
        ChatId(10),
        UserId(1),
        "tester",
        5_i32,
        true,
        "что по заявке?",
        None,
        Some(&proposal),
    )
    .await
    .unwrap();
    assert_eq!(reply.text, "#plan-1 — ждёт решения владельца");
    assert!(
        !reply.text.contains('\u{FF5C}') && !reply.text.contains("<tool_call>"),
        "{}",
        reply.text
    );
    llm.task.abort();
}

/// # Panics
///
/// Panics when the mock server setup or an assertion fails.
#[tokio::test]
async fn feature_status_markup_only_repair_falls_back_to_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("self-improve");
    write_outbox(
        &root,
        "plan-1.json",
        json!({
            "id": "plan-1", "status": "proposed", "requested_by": 1_i64,
            "goal": "сделай кнопку", "created_at": 1_i64,
        }),
    );
    let pool = open_database(&format!(
        "sqlite://{}",
        dir.path().join("state.db").display()
    ))
    .await
    .unwrap();
    let llm = mock_server(vec![
        tool_response("feature_status", json!({"id": "plan-1"})),
        reply_response("#plan-1 задеплоена"),
        reply_response(REPAIR_TOOL_MARKUP),
    ])
    .await;
    let config = ChatConfig::new(
        llm.url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let proposal = FeatureProposal {
        dir: root,
        owner_id: UserId(1),
    };
    let reply = chat_reply_with_proposal!(
        &config,
        &pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::default(),
        ChatId(10),
        UserId(1),
        "tester",
        5_i32,
        true,
        "что по заявке?",
        None,
        Some(&proposal),
    )
    .await
    .unwrap();
    assert_eq!(reply.text, "#plan-1: ждёт решения владельца: сделай кнопку");
    assert!(!reply.text.contains('\u{FF5C}'), "{}", reply.text);
    llm.task.abort();
}
