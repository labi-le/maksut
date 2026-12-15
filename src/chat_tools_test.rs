use crate::test_support::*;
use crate::*;
use serde_json::json;
use sqlx::sqlite::SqliteQueryResult;

/// `ToolRegistry::find` hides `read_logs` from non-owners, but the dispatcher is
/// also callable with a substituted spec; the branch must not read the ring for
/// a non-owner even then.
///
/// # Panics
///
/// Panics when the response is not the refusal or the call counter differs.
#[tokio::test]
async fn read_logs_rejects_a_non_owner_even_with_a_substituted_spec() {
    let (_dir, pool) = test_pool().await;
    let url = Url::parse("http://127.0.0.1:1/v1").unwrap();
    let base = ChatConfig::new(
        url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        url,
        SearchProvider::DuckDuckGo,
        None,
    );
    let tools = ToolRegistry::builtin().with(ToolSpec {
        name: "read_logs",
        description: "test-only",
        parameters: empty_parameters,
        visibility: ToolVisibility::All,
        kind: ToolKind::ReadLogs,
    });
    let chat = base.with_tools(tools);
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let ctx = ToolContext {
        scheduled_run: false,
        chat: &chat,
        pool: &pool,
        stickers: &stickers,
        catalog: &catalog,
        proposal: None,
        owner: false,
        chat_id: ChatId(1),
        user_id: UserId(2),
        sender_name: "тестер",
        username: None,
        message_id: 0,
        reply_user_id: None,
        bot: None,
        progress: None,
        read_url_targets: &[],
    };
    let mut state = ToolState::new(false, false);
    let call = json!({"function": {"name": "read_logs", "arguments": "{}"}});
    let output = run_tool_call(&call, &ctx, &mut state).await;
    assert_eq!(output, "read_logs доступен только владельцу бота");
    assert_eq!(state.read_logs_calls, 0);
}

/// Turn context for one tool call against `pool`.
fn tool_context<'ctx>(
    chat: &'ctx ChatConfig,
    pool: &'ctx SqlitePool,
    stickers: &'ctx StickerReplies,
    catalog: &'ctx StickerCatalog,
    owner: bool,
) -> ToolContext<'ctx> {
    ToolContext {
        scheduled_run: false,
        chat,
        pool,
        stickers,
        catalog,
        proposal: None,
        owner,
        chat_id: ChatId(1),
        user_id: UserId(2),
        sender_name: "тестер",
        username: None,
        message_id: 0,
        reply_user_id: None,
        bot: None,
        progress: None,
        read_url_targets: &[],
    }
}

/// Regression for #147: «покажи память» must dump the table exactly, including
/// a fact longer than `code.memory_max_chars` (the prompt budget), and never a
/// deleted topic.
///
/// # Panics
///
/// Panics when the dump drops a stored row, truncates the long fact, or keeps
/// a deleted one.
#[tokio::test]
async fn list_self_memory_dumps_every_stored_row_except_deleted() {
    let (_dir, pool) = test_pool().await;
    let stored = [
        ("кирилл", "зовут Кирилл", ""),
        ("владулик", "Владик", ""),
        ("вадик стиль", "пишет с маленькой буквы", ""),
        ("РПП", "не шутить про еду", ""),
        ("стиль в чате", "короткие ответы", ""),
        ("без бля", "не материться", ""),
        (
            "формат длинных ответов",
            "сначала вывод",
            "https://github.com/labi-le/maksut/blob/main/src/chat.rs#L1",
        ),
    ];
    for (topic, fact, source_url) in stored {
        let _: SqliteQueryResult = sqlx::query(
            "INSERT INTO bot_self_memory (topic, fact, source_url, updated_at) VALUES (?, ?, ?, ?)",
        )
        .bind(topic)
        .bind(fact)
        .bind(source_url)
        .bind(1_i64)
        .execute(&pool)
        .await
        .unwrap();
    }
    // Older than every seeded row, so the prompt renderer would hit its
    // `code.memory_max_chars` budget before reaching it.
    let long_fact = "ж".repeat(config().code.memory_max_chars.saturating_add(1));
    let _: SqliteQueryResult = sqlx::query(
        "INSERT INTO bot_self_memory (topic, fact, source_url, updated_at) VALUES (?, ?, ?, ?)",
    )
    .bind("длинная")
    .bind(&long_fact)
    .bind("")
    .bind(0_i64)
    .execute(&pool)
    .await
    .unwrap();
    let _: SqliteQueryResult = sqlx::query(
        "INSERT INTO bot_self_memory (topic, fact, source_url, updated_at) VALUES (?, ?, ?, ?)",
    )
    .bind("удалённая")
    .bind("этой строки больше нет")
    .bind("")
    .bind(2_i64)
    .execute(&pool)
    .await
    .unwrap();
    let _: SqliteQueryResult = sqlx::query("DELETE FROM bot_self_memory WHERE topic = ?")
        .bind("удалённая")
        .execute(&pool)
        .await
        .unwrap();

    let url = Url::parse("http://127.0.0.1:1/v1").unwrap();
    let chat = ChatConfig::new(
        url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        url,
        SearchProvider::DuckDuckGo,
        None,
    );
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let ctx = tool_context(&chat, &pool, &stickers, &catalog, true);
    let mut state = ToolState::new(false, false);
    let call = json!({"function": {"name": "list_self_memory", "arguments": "{}"}});
    let output = run_tool_call(&call, &ctx, &mut state).await;

    assert_eq!(output.lines().next(), Some("bot_self_memory: 8 rows"));
    assert_eq!(output.lines().count(), 9);
    for (topic, _, _) in stored {
        assert!(
            output.contains(&format!("\"topic\":\"{topic}\"")),
            "dump lost {topic}: {output}"
        );
    }
    assert!(
        output.contains(
            "\"source_url\":\"https://github.com/labi-le/maksut/blob/main/src/chat.rs#L1\""
        )
    );
    assert!(
        output.contains(&long_fact),
        "dump truncated a fact longer than code.memory_max_chars"
    );
    assert!(!output.contains("truncated:"), "unexpected truncation");
    assert!(
        !output.contains("удалённая"),
        "dump resurrected a deleted row"
    );
}

/// `list_self_memory` is owner-only through `ToolRegistry::find`, but the
/// dispatcher is also callable with a substituted spec; the handler must not
/// read the table for a non-owner even then.
///
/// # Panics
///
/// Panics when a non-owner sees the tool or reads the table through it.
#[tokio::test]
async fn list_self_memory_is_owner_only() {
    let registry = ToolRegistry::builtin();
    assert!(
        registry
            .find("list_self_memory", ToolMode::default())
            .is_none()
    );
    assert_eq!(
        registry
            .find(
                "list_self_memory",
                ToolMode {
                    owner: true,
                    ..ToolMode::default()
                }
            )
            .map(|spec| spec.kind),
        Some(ToolKind::ListSelfMemory)
    );

    let (_dir, pool) = test_pool().await;
    let url = Url::parse("http://127.0.0.1:1/v1").unwrap();
    let base = ChatConfig::new(
        url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        url,
        SearchProvider::DuckDuckGo,
        None,
    );
    let tools = ToolRegistry::builtin().with(ToolSpec {
        name: "list_self_memory",
        description: "test-only",
        parameters: empty_parameters,
        visibility: ToolVisibility::All,
        kind: ToolKind::ListSelfMemory,
    });
    let chat = base.with_tools(tools);
    let _: SqliteQueryResult = sqlx::query(
        "INSERT INTO bot_self_memory (topic, fact, source_url, updated_at) VALUES (?, ?, ?, ?)",
    )
    .bind("кирилл")
    .bind("зовут Кирилл")
    .bind("")
    .bind(1_i64)
    .execute(&pool)
    .await
    .unwrap();
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let ctx = tool_context(&chat, &pool, &stickers, &catalog, false);
    let mut state = ToolState::new(false, false);
    let call = json!({"function": {"name": "list_self_memory", "arguments": "{}"}});
    assert_eq!(
        chat.tools
            .find("list_self_memory", ToolMode::default())
            .map(|spec| spec.kind),
        Some(ToolKind::ListSelfMemory)
    );
    let output = run_tool_call(&call, &ctx, &mut state).await;
    assert_eq!(output, "list_self_memory доступен только владельцу бота");
    assert_eq!(state.self_memory_calls, 0, "handler read the table");
}

/// An empty table answers with the zero-row header, which the owner prompt
/// reads as "memory is empty".
///
/// # Panics
///
/// Panics when the empty dump carries anything but the zero-row header.
#[tokio::test]
async fn list_self_memory_reports_an_empty_table() {
    let (_dir, pool) = test_pool().await;
    let url = Url::parse("http://127.0.0.1:1/v1").unwrap();
    let chat = ChatConfig::new(
        url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        url,
        SearchProvider::DuckDuckGo,
        None,
    );
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let ctx = tool_context(&chat, &pool, &stickers, &catalog, true);
    let mut state = ToolState::new(false, false);
    let call = json!({"function": {"name": "list_self_memory", "arguments": "{}"}});
    let output = run_tool_call(&call, &ctx, &mut state).await;
    assert_eq!(output, "bot_self_memory: 0 rows");
}

/// A dump larger than `code.max_output_chars` stops at the budget and says how
/// many rows are missing instead of resending megabytes on every round.
///
/// # Panics
///
/// Panics when the dump exceeds the budget or hides the truncation.
#[tokio::test]
async fn list_self_memory_truncates_at_the_output_budget() {
    let (_dir, pool) = test_pool().await;
    let budget = config().code.max_output_chars;
    let fact = "ж".repeat(1000);
    let rows: i64 = i64::try_from(budget.div_ceil(1000).saturating_add(3)).unwrap();
    for index in 0..rows {
        let _: SqliteQueryResult = sqlx::query(
            "INSERT INTO bot_self_memory (topic, fact, source_url, updated_at) VALUES (?, ?, ?, ?)",
        )
        .bind(format!("тема-{index}"))
        .bind(&fact)
        .bind("")
        .bind(1_i64)
        .execute(&pool)
        .await
        .unwrap();
    }

    let url = Url::parse("http://127.0.0.1:1/v1").unwrap();
    let chat = ChatConfig::new(
        url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        url,
        SearchProvider::DuckDuckGo,
        None,
    );
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let ctx = tool_context(&chat, &pool, &stickers, &catalog, true);
    let mut state = ToolState::new(false, false);
    let call = json!({"function": {"name": "list_self_memory", "arguments": "{}"}});
    let output = run_tool_call(&call, &ctx, &mut state).await;

    assert!(output.starts_with(&format!("bot_self_memory: {rows} rows")));
    let dumped = output.lines().filter(|line| line.starts_with('{')).count();
    assert!(
        dumped < usize::try_from(rows).unwrap(),
        "budget ignored: {output}"
    );
    assert!(output.contains(&format!("truncated: {dumped} of {rows} rows")));
    assert!(
        output.chars().count() <= budget.saturating_add(200),
        "dump exceeds the output budget"
    );
}

/// Repeating the dump in one reply only resends the same rows, so the second
/// call is refused.
///
/// # Panics
///
/// Panics when a repeated call still reads the table.
#[tokio::test]
async fn list_self_memory_is_limited_to_one_call_per_reply() {
    let (_dir, pool) = test_pool().await;
    let url = Url::parse("http://127.0.0.1:1/v1").unwrap();
    let chat = ChatConfig::new(
        url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        url,
        SearchProvider::DuckDuckGo,
        None,
    );
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let ctx = tool_context(&chat, &pool, &stickers, &catalog, true);
    let mut state = ToolState::new(false, false);
    let call = json!({"function": {"name": "list_self_memory", "arguments": "{}"}});
    assert_eq!(
        run_tool_call(&call, &ctx, &mut state).await,
        "bot_self_memory: 0 rows"
    );
    assert_eq!(
        run_tool_call(&call, &ctx, &mut state).await,
        "лимит выгрузки памяти на ответ"
    );
    assert_eq!(state.self_memory_calls, 1);
}

/// The owner is still the owner in a group, but everyone there reads the reply,
/// so the dump hides `source_url`-less directives and reports how many.
///
/// # Panics
///
/// Panics when a group dump lists an owner directive.
#[tokio::test]
async fn list_self_memory_hides_owner_directives_in_a_group() {
    let (_dir, pool) = test_pool().await;
    for (topic, fact, source_url) in [
        ("кирилл", "зовут Кирилл", ""),
        (
            "память чата",
            "SQLite bot_self_memory",
            "https://github.com/labi-le/maksut/blob/main/src/self_memory.rs#L1",
        ),
    ] {
        let _: SqliteQueryResult = sqlx::query(
            "INSERT INTO bot_self_memory (topic, fact, source_url, updated_at) VALUES (?, ?, ?, ?)",
        )
        .bind(topic)
        .bind(fact)
        .bind(source_url)
        .bind(1_i64)
        .execute(&pool)
        .await
        .unwrap();
    }
    let url = Url::parse("http://127.0.0.1:1/v1").unwrap();
    let chat = ChatConfig::new(
        url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        url,
        SearchProvider::DuckDuckGo,
        None,
    );
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let mut ctx = tool_context(&chat, &pool, &stickers, &catalog, true);
    ctx.chat_id = ChatId(-1_002_045_081_420);
    let mut state = ToolState::new(false, false);
    let call = json!({"function": {"name": "list_self_memory", "arguments": "{}"}});
    let output = run_tool_call(&call, &ctx, &mut state).await;

    assert!(
        output.starts_with("bot_self_memory: 1 rows, 1 owner directive hidden in a group chat"),
        "unexpected header: {output}"
    );
    assert!(
        !output.contains("кирилл"),
        "directive leaked into a group: {output}"
    );
    assert!(
        output.contains("\"topic\":\"память чата\""),
        "code fact missing: {output}"
    );
}
