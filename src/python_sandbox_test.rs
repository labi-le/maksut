use crate::chat::round_request;
use crate::chat_tools::python_tool_with;
use crate::python_sandbox::*;
use crate::test_support::*;
use crate::*;
use serde_json::json;
use std::thread;
use tokio::net::{UnixListener, UnixStream};

/// # Panics
///
/// Panics when the parse or cap expectations drift.
#[test]
fn parse_response_rejects_malformed_and_foreign_frames() {
    let ok = json!({
        "version": 1_u64,
        "request_id": "r1",
        "category": "ok",
        "exit_code": 0_i32,
        "stdout": "hi",
        "stderr": "",
        "truncated": false,
    });
    let parsed = parse_response(&ok.to_string(), "r1", 1024).expect("valid frame");
    assert_eq!(parsed.category, SandboxCategory::Ok);
    assert_eq!(parsed.stdout, "hi");
    assert!(parse_response(&ok.to_string(), "other", 1024).is_none());
    let wrong_version = json!({"version": 2_u64, "request_id": "r1", "category": "ok", "exit_code": 0_i32, "stdout": "", "stderr": "", "truncated": false});
    assert!(parse_response(&wrong_version.to_string(), "r1", 1024).is_none());
    let unknown_category = json!({"version": 1_u64, "request_id": "r1", "category": "exploded", "exit_code": 0_i32, "stdout": "", "stderr": "", "truncated": false});
    assert!(parse_response(&unknown_category.to_string(), "r1", 1024).is_none());
    let extra_key = json!({"version": 1_u64, "request_id": "r1", "category": "ok", "exit_code": 0_i32, "stdout": "", "stderr": "", "truncated": false, "extra": 1_i32});
    assert!(parse_response(&extra_key.to_string(), "r1", 1024).is_none());
}

/// # Panics
///
/// Panics when UTF-8 truncation splits a character or exceeds the cap.
#[test]
fn truncates_on_char_boundary_and_caps_combined_output() {
    let text = "ж".repeat(10);
    let (cut, truncated) = truncate_utf8(&text, 5);
    assert!(truncated);
    assert!(cut.len() <= 5);
    assert_eq!(cut, "жж");
    let result = SandboxResult {
        category: SandboxCategory::Ok,
        exit_code: Some(0_i32),
        stdout: "a".repeat(20),
        stderr: "b".repeat(20),
        truncated: false,
    };
    let formatted = format_for_model(&result, 16);
    assert!(formatted.contains("[вывод обрезан]"), "{formatted}");
    assert!(formatted.chars().count() < 200_usize);
}

/// # Panics
///
/// Panics when quotas stop refusing or fail to evict the oldest entry.
#[test]
fn quota_refuses_repeat_and_evicts_oldest_when_full() {
    let mut quota = PythonQuota::default();
    let user = UserId(7);
    let chat = ChatId(-100);
    quota
        .check_and_claim(
            user,
            chat,
            Duration::from_secs(60),
            Duration::from_secs(60),
            2,
        )
        .unwrap();
    assert_eq!(
        quota.check_and_claim(
            user,
            chat,
            Duration::from_secs(60),
            Duration::from_secs(60),
            2
        ),
        Err(QuotaDenied::User)
    );
    assert_eq!(
        quota.check_and_claim(
            UserId(8),
            chat,
            Duration::from_secs(0),
            Duration::from_secs(60),
            2
        ),
        Err(QuotaDenied::Chat)
    );
    thread::sleep(Duration::from_millis(1));
    quota
        .check_and_claim(
            UserId(8),
            ChatId(9),
            Duration::from_secs(0),
            Duration::from_secs(0),
            2,
        )
        .unwrap();
    thread::sleep(Duration::from_millis(1));
    quota
        .check_and_claim(
            UserId(9),
            ChatId(10),
            Duration::from_secs(0),
            Duration::from_secs(0),
            2,
        )
        .unwrap();
    // The oldest entry (7, -100) was evicted from both maps, so it is allowed again.
    quota
        .check_and_claim(
            user,
            chat,
            Duration::from_secs(60),
            Duration::from_secs(60),
            2,
        )
        .unwrap();
    assert_eq!(
        quota.check_and_claim(
            user,
            chat,
            Duration::from_secs(60),
            Duration::from_secs(60),
            2
        ),
        Err(QuotaDenied::User)
    );
}

/// Reads one NDJSON request line from `stream` with a small bound.
///
/// # Panics
///
/// Panics when the peer sends no newline within the buffer.
async fn read_request_line(stream: &mut UnixStream) -> Value {
    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 4096];
    loop {
        let read = stream.read(&mut chunk).await.unwrap();
        assert!(read > 0);
        let piece = &chunk[..read];
        let newline = piece.iter().position(|byte| *byte == b'\n');
        let take = newline.unwrap_or(read);
        buffer.extend_from_slice(&piece[..take]);
        if newline.is_some() {
            break;
        }
    }
    serde_json::from_slice(&buffer).unwrap()
}

/// # Panics
///
/// Panics when the socket round trip fails or caps drift.
#[tokio::test]
async fn run_at_roundtrips_and_rejects_oversize_or_foreign_responses() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sandbox.sock");
    let listener = UnixListener::bind(&path).unwrap();
    let server = tokio::spawn(async move {
        for _ in 0..4_u32 {
            let (mut stream, _) = listener.accept().await.unwrap();
            let request = read_request_line(&mut stream).await;
            let request_id = request
                .get("request_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let code = request.get("code").and_then(Value::as_str);
            let response = match code {
                Some("ok") => json!({
                    "version": 1_u64,
                    "request_id": request_id,
                    "category": "ok",
                    "exit_code": 0_i32,
                    "stdout": "h",
                    "stderr": "",
                    "truncated": false,
                }),
                Some("foreign") => json!({
                    "version": 1_u64,
                    "request_id": "someone-else",
                    "category": "ok",
                    "exit_code": 0_i32,
                    "stdout": "",
                    "stderr": "",
                    "truncated": false,
                }),
                _ => json!({
                    "version": 1_u64,
                    "request_id": request_id,
                    "category": "timeout",
                    "exit_code": null,
                    "stdout": "",
                    "stderr": "",
                    "truncated": false,
                }),
            };
            let mut line = response.to_string();
            if code != Some("eof") {
                line.push('\n');
            }
            stream.write_all(line.as_bytes()).await.unwrap();
        }
    });
    let ok = run_at(
        &path,
        Duration::from_secs(2),
        1024,
        false,
        ChatId(1),
        UserId(2),
        "ok",
    )
    .await;
    assert_eq!(ok.category, SandboxCategory::Ok);
    assert_eq!(ok.stdout, "h");
    let foreign = run_at(
        &path,
        Duration::from_secs(2),
        1024,
        false,
        ChatId(1),
        UserId(2),
        "foreign",
    )
    .await;
    assert_eq!(foreign.category, SandboxCategory::Unhealthy);
    let timed = run_at(
        &path,
        Duration::from_secs(2),
        1024,
        false,
        ChatId(1),
        UserId(2),
        "slow",
    )
    .await;
    assert_eq!(timed.category, SandboxCategory::Timeout);
    assert_eq!(timed.exit_code, None);
    let eof = run_at(
        &path,
        Duration::from_secs(2),
        1024,
        false,
        ChatId(1),
        UserId(2),
        "eof",
    )
    .await;
    assert_eq!(eof.category, SandboxCategory::Unhealthy);
    server.await.unwrap();
}

/// Serves `count` requests with `stdout` and `stderr`, returning the parsed
/// requests the client sent.
///
/// # Panics
///
/// Panics when the socket breaks or the client sends invalid JSON.
fn spawn_server(
    listener: UnixListener,
    count: usize,
    stdout: String,
    stderr: String,
) -> JoinHandle<Vec<Value>> {
    tokio::spawn(async move {
        let mut requests = Vec::new();
        for _ in 0..count {
            let (mut stream, _) = listener.accept().await.unwrap();
            let request = read_request_line(&mut stream).await;
            let request_id = request
                .get("request_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let response = json!({
                "version": 1_u64,
                "request_id": request_id,
                "category": "ok",
                "exit_code": 0_i32,
                "stdout": stdout,
                "stderr": stderr,
                "truncated": false,
            });
            let mut line = response.to_string();
            line.push('\n');
            stream.write_all(line.as_bytes()).await.unwrap();
            stream.shutdown().await.unwrap();
            requests.push(request);
        }
        requests
    })
}

fn settings_for(socket: &Path) -> PythonSandboxSettings {
    PythonSandboxSettings {
        enabled: true,
        public_egress: false,
        socket_path: socket.display().to_string(),
        request_timeout_secs: 2,
        max_code_bytes: 32 * 1024,
        max_output_bytes: 1024,
        user_cooldown_secs: 0,
        chat_cooldown_secs: 0,
        max_rate_entries: 8,
    }
}

fn tool_ctx<'ctx>(
    chat: &'ctx ChatConfig,
    pool: &'ctx SqlitePool,
    stickers: &'ctx StickerReplies,
    catalog: &'ctx StickerCatalog,
) -> ToolContext<'ctx> {
    ToolContext {
        chat,
        pool,
        stickers,
        catalog,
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
        scheduled_run: false,
    }
}

/// # Panics
///
/// Panics when the disabled tool still connects or spends quota.
#[tokio::test]
async fn python_tool_refuses_when_disabled() {
    let (_dir, pool) = test_pool().await;
    let chat = offline_chat();
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let ctx = tool_ctx(&chat, &pool, &stickers, &catalog);
    let mut state = ToolState::new(false, false);
    let mut settings = settings_for(Path::new("/nonexistent/sandbox.sock"));
    settings.enabled = false;
    let disabled =
        python_tool_with(&settings, 1, &ctx, &mut state, &json!({"code": "print(1)"})).await;
    assert_eq!(disabled, "Инструмент недоступен.");
    assert_eq!(state.python_calls, 0);
    let call = json!({"function": {"name": "python", "arguments": "{\"code\":\"print(1)\"}"}});
    let denied = run_tool_call(&call, &ctx, &mut state).await;
    assert_eq!(denied, "Инструмент недоступен.");
    assert_eq!(state.python_calls, 0);
}

/// # Panics
///
/// Panics when extra arguments, missing code or oversized source is accepted.
#[tokio::test]
async fn python_tool_accepts_only_code_within_byte_bound() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("sandbox.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let server = spawn_server(listener, 1, "ok".into(), String::new());
    let (_db_dir, pool) = test_pool().await;
    let chat = offline_chat();
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let ctx = tool_ctx(&chat, &pool, &stickers, &catalog);
    let mut state = ToolState::new(false, false);
    let settings = settings_for(&socket);
    for bad in [
        json!({"code": "print(1)", "timeout": 1_i32}),
        json!({"code": "print(1)", "image": "evil"}),
        json!({"code": "print(1)", "owner": true}),
        json!({}),
        json!({"code": 42_i32}),
        json!({"code": "a".repeat(32 * 1024 + 1)}),
        json!({"code": "ж".repeat(16 * 1024 + 1)}),
    ] {
        let rejected = python_tool_with(&settings, 5, &ctx, &mut state, &bad).await;
        assert!(
            rejected.contains("code") || rejected.contains("лимит"),
            "{rejected}"
        );
        assert_eq!(state.python_calls, 0);
    }
    let exact = json!({"code": "a".repeat(32 * 1024)});
    let accepted = python_tool_with(&settings, 5, &ctx, &mut state, &exact).await;
    assert!(accepted.contains("вывод Python"), "{accepted}");
    assert_eq!(state.python_calls, 1);
    let mut small = settings_for(&socket);
    small.max_code_bytes = 1024;
    let rejected = python_tool_with(
        &small,
        5,
        &ctx,
        &mut state,
        &json!({"code": "a".repeat(1025)}),
    )
    .await;
    assert!(rejected.contains("1024 байт"), "{rejected}");
    assert!(!rejected.contains("32 KiB"), "{rejected}");
    let non_ascii = python_tool_with(
        &small,
        5,
        &ctx,
        &mut state,
        &json!({"code": "ж".repeat(513)}),
    )
    .await;
    assert!(non_ascii.contains("1024 байт"), "{non_ascii}");
    assert_eq!(state.python_calls, 1);
    let requests = server.await.unwrap();
    let request = &requests[0];
    let keys: Vec<&str> = request
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    let mut sorted = keys.clone();
    sorted.sort_unstable();
    assert_eq!(
        sorted,
        ["chat_id", "code", "request_id", "user_id", "version"]
    );
    assert_eq!(request["chat_id"], -100_i64);
    assert_eq!(request["user_id"], 7_i64);
    assert_eq!(request["version"], 1_i64);
}

/// # Panics
///
/// Panics when the public-egress wire flag is sent unconditionally or omitted.
#[tokio::test]
async fn public_egress_request_flag_is_opt_in() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("sandbox.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let server = spawn_server(listener, 2, "ok".into(), String::new());
    let enabled = run_at(
        &socket,
        Duration::from_secs(2),
        1024,
        true,
        ChatId(1),
        UserId(2),
        "enabled",
    )
    .await;
    assert_eq!(enabled.category, SandboxCategory::Ok);
    let disabled = run_at(
        &socket,
        Duration::from_secs(2),
        1024,
        false,
        ChatId(1),
        UserId(2),
        "disabled",
    )
    .await;
    assert_eq!(disabled.category, SandboxCategory::Ok);
    let requests = server.await.unwrap();
    assert_eq!(requests[0]["public_egress"], true);
    assert!(requests[1].get("public_egress").is_none());
}

/// # Panics
///
/// Panics when the owner is throttled or an owner call consumes others' quota.
#[tokio::test]
async fn owner_bypasses_python_quotas_without_consuming_them() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("sandbox.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let server = spawn_server(listener, 4, "ok".into(), String::new());
    let (_db_dir, pool) = test_pool().await;
    let chat = offline_chat();
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let mut owner_chat = tool_ctx(&chat, &pool, &stickers, &catalog);
    owner_chat.owner = true;
    let mut state = ToolState::new(false, false);
    let mut settings = settings_for(&socket);
    settings.user_cooldown_secs = 60;
    settings.chat_cooldown_secs = 60;
    for index in 0..3_u32 {
        let result = python_tool_with(
            &settings,
            1,
            &owner_chat,
            &mut state,
            &json!({"code": format!("print({index})")}),
        )
        .await;
        assert!(result.contains("вывод Python"), "{result}");
    }
    assert_eq!(state.python_calls, 3);

    let regular_chat = tool_ctx(&chat, &pool, &stickers, &catalog);
    let mut regular_state = ToolState::new(false, false);
    let first = python_tool_with(
        &settings,
        5,
        &regular_chat,
        &mut regular_state,
        &json!({"code": "print(4)"}),
    )
    .await;
    assert!(first.contains("вывод Python"), "{first}");
    assert_eq!(regular_state.python_calls, 1);
    let blocked = python_tool_with(
        &settings,
        5,
        &regular_chat,
        &mut regular_state,
        &json!({"code": "print(5)"}),
    )
    .await;
    assert!(blocked.contains("лимит"), "{blocked}");
    assert_eq!(regular_state.python_calls, 1);
    let requests = server.await.unwrap();
    assert_eq!(requests.len(), 4_usize);
}

/// # Panics
///
/// Panics when per-reply, per-user or per-chat limits stop working.
#[tokio::test]
async fn python_tool_enforces_per_reply_user_and_chat_limits() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("sandbox.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let server = spawn_server(listener, 1, "ok".into(), String::new());
    let (_db_dir, pool) = test_pool().await;
    let chat = offline_chat();
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let ctx = tool_ctx(&chat, &pool, &stickers, &catalog);
    let mut state = ToolState::new(false, false);
    let settings = settings_for(&socket);
    let first =
        python_tool_with(&settings, 1, &ctx, &mut state, &json!({"code": "print(1)"})).await;
    assert!(first.contains("вывод Python"), "{first}");
    let second =
        python_tool_with(&settings, 1, &ctx, &mut state, &json!({"code": "print(2)"})).await;
    assert!(second.contains("лимит запусков Python"), "{second}");
    let requests = server.await.unwrap();
    assert_eq!(requests.len(), 1_usize);

    {
        let user_chat = offline_chat();
        let user_ctx = tool_ctx(&user_chat, &pool, &stickers, &catalog);
        let mut user_state = ToolState::new(false, false);
        let mut user_settings = settings_for(Path::new("/nonexistent/cooldown.sock"));
        user_settings.user_cooldown_secs = 60;
        let mut quota = user_ctx.chat.python_quota.lock().await;
        quota
            .check_and_claim(
                UserId(7),
                ChatId(-100),
                Duration::from_secs(60),
                Duration::from_secs(0),
                8_usize,
            )
            .unwrap();
        drop(quota);
        let limited = python_tool_with(
            &user_settings,
            5,
            &user_ctx,
            &mut user_state,
            &json!({"code": "print(1)"}),
        )
        .await;
        assert!(limited.contains("лимит"), "{limited}");
        assert_eq!(user_state.python_calls, 0);
    }

    {
        let chat_chat = offline_chat();
        let mut chat_ctx = tool_ctx(&chat_chat, &pool, &stickers, &catalog);
        chat_ctx.user_id = UserId(8);
        let mut chat_state = ToolState::new(false, false);
        let mut chat_settings = settings_for(Path::new("/nonexistent/cooldown.sock"));
        chat_settings.chat_cooldown_secs = 60;
        let mut quota = chat_ctx.chat.python_quota.lock().await;
        quota
            .check_and_claim(
                UserId(99),
                ChatId(-100),
                Duration::from_secs(0),
                Duration::from_secs(60),
                8_usize,
            )
            .unwrap();
        drop(quota);
        let limited = python_tool_with(
            &chat_settings,
            5,
            &chat_ctx,
            &mut chat_state,
            &json!({"code": "print(1)"}),
        )
        .await;
        assert!(limited.contains("лимит"), "{limited}");
        assert_eq!(chat_state.python_calls, 0);
    }
}

/// # Panics
///
/// Panics when returned output escapes the configured cap.
#[tokio::test]
async fn python_tool_caps_returned_output() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("sandbox.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let server = spawn_server(listener, 1, "x".repeat(4096), "y".repeat(4096));
    let (_db_dir, pool) = test_pool().await;
    let chat = offline_chat();
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let ctx = tool_ctx(&chat, &pool, &stickers, &catalog);
    let mut state = ToolState::new(false, false);
    let mut settings = settings_for(&socket);
    settings.max_output_bytes = 64;
    let capped = python_tool_with(
        &settings,
        1,
        &ctx,
        &mut state,
        &json!({"code": "print('x' * 4096)"}),
    )
    .await;
    assert!(capped.contains("обрезан"), "{capped}");
    let stdout_part = capped.split("stdout:").nth(1).unwrap_or("");
    assert!(stdout_part.len() < 200_usize, "{capped}");
    let requests = server.await.unwrap();
    assert_eq!(requests.len(), 1_usize);
}

/// # Panics
///
/// Panics when post-read-url rounds still expose or run the python tool.
#[tokio::test]
async fn python_is_refused_after_untrusted_sources() {
    let (_dir, pool) = test_pool().await;
    let chat = offline_chat();
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let ctx = tool_ctx(&chat, &pool, &stickers, &catalog);
    let mut state = ToolState::new(false, false);
    state.untrusted_sources = true;
    let call = json!({"function": {"name": "python", "arguments": "{\"code\":\"print(1)\"}"}});
    let denied = run_tool_call(&call, &ctx, &mut state).await;
    assert!(denied.contains("недоверенных"), "{denied}");
    assert_eq!(state.python_calls, 0);
}

fn payload_mentions(tools: &ToolRegistry, mode: ToolMode, name: &str) -> bool {
    tools
        .payload_for_mode(mode)
        .and_then(|value| value.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .any(|tool| tool.pointer("/function/name").and_then(Value::as_str) == Some(name))
}

/// # Panics
///
/// Panics when `read_url` does not mark the turn untrusted or python still runs.
#[tokio::test]
async fn read_url_blocks_python_after_untrusted_content() {
    let (_dir, pool) = test_pool().await;
    let chat = offline_chat();
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let targets = vec![Url::parse("http://127.0.0.1/secret").unwrap()];
    let mut ctx = tool_ctx(&chat, &pool, &stickers, &catalog);
    ctx.read_url_targets = &targets;
    let mut state = ToolState::new(false, false);
    let read_call = json!({
        "function": {
            "name": "read_url",
            "arguments": "{\"url\":\"http://127.0.0.1/secret\"}"
        }
    });
    let read_output = run_tool_call(&read_call, &ctx, &mut state).await;
    assert!(!read_output.is_empty(), "read_url returned nothing");
    assert!(
        state.untrusted_sources,
        "read_url must mark untrusted content"
    );
    assert_eq!(state.read_url_calls, 1);
    let python_call =
        json!({"function": {"name": "python", "arguments": "{\"code\":\"print(1)\"}"}});
    let denied = run_tool_call(&python_call, &ctx, &mut state).await;
    assert!(denied.contains("недоверенных"), "{denied}");
    assert_eq!(state.python_calls, 0);
}

/// # Panics
///
/// Panics when `web_search` does not mark the turn untrusted or python still runs.
#[tokio::test]
async fn web_search_blocks_python_after_untrusted_content() {
    let (_db_dir, pool) = test_pool().await;
    let search = mock_server(vec![
        r#"<a rel="nofollow" class="result__a" href="https://example.com/page">Example</a><a class="result__snippet">Snippet</a>"#.into(),
    ])
    .await;
    let llm_url = Url::parse("http://127.0.0.1:9/v1").unwrap();
    let chat = ChatConfig::new(
        llm_url.clone(),
        "key".into(),
        "test".into(),
        search.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let ctx = tool_ctx(&chat, &pool, &stickers, &catalog);
    let mut state = ToolState::new(false, false);
    let search_call = json!({
        "function": {
            "name": "web_search",
            "arguments": "{\"query\":\"rust ownership\"}"
        }
    });
    let output = run_tool_call(&search_call, &ctx, &mut state).await;
    assert!(!output.is_empty(), "{output}");
    assert!(
        state.untrusted_sources,
        "web_search must mark untrusted content"
    );
    assert_eq!(state.search_calls, 1);
    let python_call =
        json!({"function": {"name": "python", "arguments": "{\"code\":\"print(1)\"}"}});
    let denied = run_tool_call(&python_call, &ctx, &mut state).await;
    assert!(denied.contains("недоверенных"), "{denied}");
    assert_eq!(state.python_calls, 0);
    search.task.abort();
}

/// # Panics
///
/// Panics when GitHub lookups do not mark the turn untrusted or python still runs.
#[tokio::test]
async fn github_lookup_blocks_python_after_untrusted_content() {
    let (_dir, pool) = test_pool().await;
    let chat = offline_chat();
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let ctx = tool_ctx(&chat, &pool, &stickers, &catalog);
    let invalid_search = format!(r#"{{"query":"{}"}}"#, "x".repeat(201));
    for (name, args) in [
        ("github_issue", "{}".to_owned()),
        ("github_search", invalid_search),
    ] {
        let mut state = ToolState::new(false, false);
        let call = json!({
            "function": {"name": name, "arguments": args}
        });
        let output = run_tool_call(&call, &ctx, &mut state).await;
        assert!(!output.is_empty(), "{name} returned nothing");
        assert!(
            state.untrusted_sources,
            "{name} must mark GitHub results untrusted"
        );
        let python_call =
            json!({"function": {"name": "python", "arguments": "{\"code\":\"print(1)\"}"}});
        let denied = run_tool_call(&python_call, &ctx, &mut state).await;
        assert!(denied.contains("недоверенных"), "{name}: {denied}");
        assert_eq!(state.python_calls, 0);
    }
}

/// # Panics
///
/// Panics when `transcribe_image` does not mark the turn untrusted or python still runs.
#[tokio::test]
async fn transcribe_image_blocks_python_after_untrusted_content() {
    let (_dir, pool) = test_pool().await;
    let chat = offline_chat();
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let ctx = tool_ctx(&chat, &pool, &stickers, &catalog);
    let mut state = ToolState::new(false, false);
    let call = json!({
        "function": {"name": "transcribe_image", "arguments": "{\"message_id\":123}"}
    });
    let output = run_tool_call(&call, &ctx, &mut state).await;
    assert!(!output.is_empty(), "transcribe_image returned nothing");
    assert!(
        state.untrusted_sources,
        "transcribe_image must mark OCR text untrusted"
    );
    assert_eq!(state.transcribe_calls, 1);
    let python_call =
        json!({"function": {"name": "python", "arguments": "{\"code\":\"print(1)\"}"}});
    let denied = run_tool_call(&python_call, &ctx, &mut state).await;
    assert!(denied.contains("недоверенных"), "{denied}");
    assert_eq!(state.python_calls, 0);
}

/// # Panics
///
/// Panics when research does not mark the turn untrusted or python still runs.
#[tokio::test]
async fn research_blocks_python_after_untrusted_content() {
    let (_db_dir, pool) = test_pool().await;
    let search = mock_server(vec![
        r#"<a rel="nofollow" class="result__a" href="https://example.com/page">Example</a><a class="result__snippet">Snippet</a>"#.into(),
        r#"<a rel="nofollow" class="result__a" href="https://example.com/page">Example</a><a class="result__snippet">Snippet</a>"#.into(),
    ])
    .await;
    let llm_url = Url::parse("http://127.0.0.1:9/v1").unwrap();
    let chat = ChatConfig::new(
        llm_url.clone(),
        "key".into(),
        "test".into(),
        search.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let mut ctx = tool_ctx(&chat, &pool, &stickers, &catalog);
    ctx.owner = true;
    let mut state = ToolState::new(false, false);
    let research_call = json!({
        "function": {
            "name": "research",
            "arguments": "{\"question\":\"чем отличается ownership от borrowing\",\"queries\":[\"rust ownership rules\",\"rust borrowing rules\"]}"
        }
    });
    let output = run_tool_call(&research_call, &ctx, &mut state).await;
    assert!(!output.is_empty(), "research returned nothing");
    assert!(state.research.used, "research must enter research mode");
    assert!(
        state.untrusted_sources,
        "research must mark untrusted sources"
    );
    let python_call =
        json!({"function": {"name": "python", "arguments": "{\"code\":\"print(1)\"}"}});
    let denied = run_tool_call(&python_call, &ctx, &mut state).await;
    assert!(
        denied.contains("недоступен") || denied.contains("недоверенных"),
        "{denied}"
    );
    assert_eq!(state.python_calls, 0);
    search.task.abort();
}

/// # Panics
///
/// Panics when `round_request` exposes python after untrusted sources or research.
#[tokio::test]
async fn round_request_hides_python_in_payload_after_untrusted_sources() {
    let (_dir, pool) = test_pool().await;
    let mut chat = offline_chat();
    chat.python_enabled = true;
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let ctx = tool_ctx(&chat, &pool, &stickers, &catalog);
    let turn = ChatTurn {
        chat_id: ChatId(-100),
        user_id: UserId(7),
        sender_name: "тестер",
        username: None,
        message_id: 0_i32,
        reply_user_id: None,
        owner: false,
        prompt: "посчитай",
        image: None,
        effort: None,
        followup: false,
        mode: TurnMode::Chat,
        router_mode: RouterMode::Off,
        reply_context: None,
        bot: None,
    };
    let messages: Vec<Value> = Vec::new();
    let mut state = ToolState::new(false, false);
    let enabled = round_request(&ctx, &messages, &turn, &state, None, 100, false);
    assert!(enabled.tool_mode().python);
    assert!(payload_mentions(&chat.tools, enabled.tool_mode(), "python"));

    state.untrusted_sources = true;
    let blocked = round_request(&ctx, &messages, &turn, &state, None, 100, false);
    assert!(!blocked.tool_mode().python);
    assert!(!payload_mentions(
        &chat.tools,
        blocked.tool_mode(),
        "python"
    ));

    state.untrusted_sources = false;
    state.research.used = true;
    let researched = round_request(&ctx, &messages, &turn, &state, None, 100, false);
    assert!(!payload_mentions(
        &chat.tools,
        researched.tool_mode(),
        "python"
    ));
}
