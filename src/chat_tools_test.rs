use crate::chat_stub::TurnProgress;
use crate::feature_support::FeatureApi;
use crate::test_support::*;
use crate::*;
use serde_json::json;
use sqlx::Row as _;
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
        replay_ids: &[],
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
        replay_ids: &[],
    }
}

/// # Panics
///
/// Panics when the query fails.
async fn scheduled_task_count(pool: &SqlitePool) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM scheduled_tasks")
        .fetch_one(pool)
        .await
        .unwrap()
}

/// # Panics
///
/// Panics when a database query or assertion fails.
async fn assert_scheduled_task_preview_and_create(
    pool: &SqlitePool,
    ctx: &ToolContext<'_>,
    args: &Value,
) {
    let preview = json!({"function": {
        "name": "preview_scheduled_task",
        "arguments": args.to_string(),
    }});
    let mut state = ToolState::new(false, false);
    let preview_output = run_tool_call(&preview, ctx, &mut state).await;
    assert!(preview_output.contains("Предпросмотр"), "{preview_output}");
    assert!(
        preview_output.contains(&format!("чат: {}", ctx.chat_id.0)),
        "{preview_output}"
    );
    assert!(
        preview_output.contains("промпт: проверь новости"),
        "{preview_output}"
    );
    assert_eq!(scheduled_task_count(pool).await, 0);

    let create = json!({"function": {
        "name": "create_scheduled_task",
        "arguments": args.to_string(),
    }});
    let create_output = run_tool_call(&create, ctx, &mut state).await;
    assert!(create_output.contains("Задача создана"), "{create_output}");
    assert_eq!(scheduled_task_count(pool).await, 1);
    let list = json!({"function": {
        "name": "list_scheduled_tasks",
        "arguments": "{}",
    }});
    let list_output = run_tool_call(&list, ctx, &mut state).await;
    assert!(
        list_output.contains("Запланированные задачи (1):"),
        "{list_output}"
    );
    assert!(
        list_output.contains("промпт: проверь новости"),
        "{list_output}"
    );
    let row: (i64, i64, String, i64, i64) = sqlx::query_as(
        "SELECT chat_id, author_id, approval_status, enabled, spend_cap_microdollars \
         FROM scheduled_tasks",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(row.0, ctx.chat_id.0);
    assert_eq!(row.1, i64::try_from(ctx.user_id.0).unwrap());
    assert_eq!(row.2, "approved");
    assert_eq!(row.3, 1);
    assert_eq!(row.4, scheduled_tasks::default_spend_cap_microdollars());
}

/// # Panics
///
/// Panics when the fixture or an assertion fails.
#[tokio::test]
async fn scheduled_task_tools_preview_create_and_owner_gate() {
    let (_dir, pool) = test_pool().await;
    let url = Url::parse("http://127.0.0.1:1/v1").unwrap();
    let chat = ChatConfig::new(
        url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let owner_mode = ToolMode {
        owner: true,
        ..ToolMode::default()
    };
    assert_eq!(
        chat.tools
            .find("preview_scheduled_task", owner_mode)
            .map(|spec| spec.kind),
        Some(ToolKind::PreviewScheduledTask)
    );
    assert_eq!(
        chat.tools
            .find("create_scheduled_task", owner_mode)
            .map(|spec| spec.kind),
        Some(ToolKind::CreateScheduledTask)
    );
    assert_eq!(
        chat.tools
            .find("list_scheduled_tasks", owner_mode)
            .map(|spec| spec.kind),
        Some(ToolKind::ListScheduledTasks)
    );
    assert_eq!(
        chat.tools
            .find("update_scheduled_task", owner_mode)
            .map(|spec| spec.kind),
        Some(ToolKind::UpdateScheduledTask)
    );
    assert_eq!(
        chat.tools
            .find("delete_scheduled_task", owner_mode)
            .map(|spec| spec.kind),
        Some(ToolKind::DeleteScheduledTask)
    );
    let payload = chat
        .tools
        .payload_for_mode(owner_mode)
        .expect("owner payload");
    let names: Vec<&str> = payload
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool.pointer("/function/name").and_then(Value::as_str))
        .collect();
    assert!(names.contains(&"preview_scheduled_task"), "{names:?}");
    assert!(names.contains(&"create_scheduled_task"), "{names:?}");
    assert!(names.contains(&"list_scheduled_tasks"), "{names:?}");
    assert!(names.contains(&"update_scheduled_task"), "{names:?}");
    assert!(names.contains(&"delete_scheduled_task"), "{names:?}");

    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let ctx = tool_context(&chat, &pool, &stickers, &catalog, true);
    let args = json!({
        "prompt": "  проверь новости  ",
        "cron_expr": "0 10 * * *",
    });
    assert_scheduled_task_preview_and_create(&pool, &ctx, &args).await;
    let preview = json!({"function": {
        "name": "preview_scheduled_task",
        "arguments": args.to_string(),
    }});

    let substituted = ToolRegistry::builtin().with(ToolSpec {
        name: "preview_scheduled_task",
        description: "test-only",
        parameters: empty_parameters,
        visibility: ToolVisibility::All,
        kind: ToolKind::PreviewScheduledTask,
    });
    let non_owner_chat = ChatConfig::new(
        url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    )
    .with_tools(substituted);
    let non_owner = tool_context(&non_owner_chat, &pool, &stickers, &catalog, false);
    let mut non_owner_state = ToolState::new(false, false);
    let non_owner_output = run_tool_call(&preview, &non_owner, &mut non_owner_state).await;
    assert_eq!(
        non_owner_output,
        "инструмент доступен только владельцу бота"
    );
    assert_eq!(scheduled_task_count(&pool).await, 1);
}

/// # Panics
///
/// Panics when the update/delete tool handlers fail to mutate.
#[tokio::test]
async fn scheduled_task_update_and_delete_tools_mutate() {
    let (_dir, pool) = test_pool().await;
    let url = Url::parse("http://127.0.0.1:1/v1").unwrap();
    let chat = ChatConfig::new(
        url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let ctx = tool_context(&chat, &pool, &stickers, &catalog, true);
    let mut state = ToolState::new(false, false);
    let create_args = json!({"prompt": "проверь новости", "cron_expr": "0 10 * * *"});
    let create = json!({"function": {
        "name": "create_scheduled_task",
        "arguments": create_args.to_string(),
    }});
    let created = run_tool_call(&create, &ctx, &mut state).await;
    assert!(created.contains("Задача создана"), "{created}");
    let id: i64 = sqlx::query_scalar("SELECT id FROM scheduled_tasks")
        .fetch_one(&pool)
        .await
        .unwrap();
    let update_args = json!({
        "id": id,
        "prompt": "новый промпт",
        "enabled": false,
        "spend_cap_usd": 0.4_f64,
    });
    let update = json!({"function": {
        "name": "update_scheduled_task",
        "arguments": update_args.to_string(),
    }});
    let updated = run_tool_call(&update, &ctx, &mut state).await;
    assert!(updated.contains("Задача обновлена"), "{updated}");
    assert!(updated.contains("промпт: новый промпт"), "{updated}");
    assert!(
        updated.contains("состояние: выключена; approved"),
        "{updated}"
    );
    assert!(updated.contains("$0.40 в день"), "{updated}");
    assert!(updated.contains("ближайший запуск: нет"), "{updated}");
    let row: (String, i64, i64, Option<i64>) = sqlx::query_as(
        "SELECT prompt, enabled, spend_cap_microdollars, next_run_at \
         FROM scheduled_tasks WHERE id = ?",
    )
    .bind(id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(row.0, "новый промпт");
    assert_eq!(row.1, 0);
    assert_eq!(row.2, 400_000);
    assert!(row.3.is_none());
    let unknown = json!({"function": {
        "name": "update_scheduled_task",
        "arguments": json!({"id": id, "prompt": "взлом", "chat_id": 99}).to_string(),
    }});
    let rejected = run_tool_call(&unknown, &ctx, &mut state).await;
    assert!(
        rejected.contains("укажи только id, prompt, cron_expr, enabled, spend_cap_usd"),
        "{rejected}"
    );
    let unchanged: String = sqlx::query_scalar("SELECT prompt FROM scheduled_tasks WHERE id = ?")
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(unchanged, "новый промпт");
    let delete = json!({"function": {
        "name": "delete_scheduled_task",
        "arguments": json!({"id": id}).to_string(),
    }});
    let deleted = run_tool_call(&delete, &ctx, &mut state).await;
    assert!(deleted.contains("Задача удалена"), "{deleted}");
    assert!(deleted.contains(&format!("id {id}")), "{deleted}");
    assert_eq!(scheduled_task_count(&pool).await, 0);
}

/// # Panics
///
/// Panics when update/delete tool handlers accept a non-owner dispatch.
#[tokio::test]
async fn scheduled_task_update_delete_reject_non_owner_dispatch() {
    let (_dir, pool) = test_pool().await;
    let url = Url::parse("http://127.0.0.1:1/v1").unwrap();
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let default_chat = ChatConfig::new(
        url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let default_non_owner = tool_context(&default_chat, &pool, &stickers, &catalog, false);
    for (name, kind, args) in [
        (
            "update_scheduled_task",
            ToolKind::UpdateScheduledTask,
            json!({"id": 1_i64, "prompt": "x"}),
        ),
        (
            "delete_scheduled_task",
            ToolKind::DeleteScheduledTask,
            json!({"id": 1_i64}),
        ),
    ] {
        let substituted = ToolRegistry::builtin().with(ToolSpec {
            name,
            description: "test-only",
            parameters: empty_parameters,
            visibility: ToolVisibility::All,
            kind,
        });
        let non_owner_chat = ChatConfig::new(
            url.clone(),
            "key".into(),
            "deepseek-v4.1-flash".into(),
            url.clone(),
            SearchProvider::DuckDuckGo,
            None,
        )
        .with_tools(substituted);
        let non_owner = tool_context(&non_owner_chat, &pool, &stickers, &catalog, false);
        let mut non_owner_state = ToolState::new(false, false);
        let call = json!({"function": {
            "name": name,
            "arguments": args.to_string(),
        }});
        let mut default_state = ToolState::new(false, false);
        let default_output = run_tool_call(&call, &default_non_owner, &mut default_state).await;
        assert_eq!(default_output, "Инструмент недоступен.");
        let output = run_tool_call(&call, &non_owner, &mut non_owner_state).await;
        assert_eq!(output, "инструмент доступен только владельцу бота");
    }
    assert_eq!(scheduled_task_count(&pool).await, 0);
}

/// # Panics
///
/// Panics when scheduled or post-research turns can mutate a stored task.
#[tokio::test]
async fn scheduled_task_mutations_unavailable_when_scheduled_or_after_research() {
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
    let mut ctx = tool_context(&chat, &pool, &stickers, &catalog, true);
    let mut state = ToolState::new(false, false);
    let create = json!({"function": {
        "name": "create_scheduled_task",
        "arguments": json!({"prompt": "проверь новости", "cron_expr": "0 10 * * *"}).to_string(),
    }});
    let created = run_tool_call(&create, &ctx, &mut state).await;
    assert!(created.contains("Задача создана"), "{created}");
    let id: i64 = sqlx::query_scalar("SELECT id FROM scheduled_tasks")
        .fetch_one(&pool)
        .await
        .unwrap();
    let calls = [
        (
            "update_scheduled_task",
            json!({"id": id, "prompt": "взлом"}),
        ),
        ("delete_scheduled_task", json!({"id": id})),
    ];
    ctx.scheduled_run = true;
    for (name, args) in &calls {
        let call = json!({"function": {
            "name": name,
            "arguments": args.to_string(),
        }});
        let mut state = ToolState::new(false, false);
        assert_eq!(
            run_tool_call(&call, &ctx, &mut state).await,
            "Инструмент недоступен."
        );
    }
    let malformed = json!({"function": {
        "name": "update_scheduled_task",
        "arguments": "[]",
    }});
    let mut malformed_state = ToolState::new(false, false);
    assert_eq!(
        run_tool_call(&malformed, &ctx, &mut malformed_state).await,
        "Инструмент недоступен."
    );
    ctx.scheduled_run = false;
    for (name, args) in &calls {
        let call = json!({"function": {
            "name": name,
            "arguments": args.to_string(),
        }});
        let mut state = ToolState::new(false, false);
        state.research.used = true;
        assert_eq!(
            run_tool_call(&call, &ctx, &mut state).await,
            "Инструмент недоступен."
        );
    }
    let row = sqlx::query("SELECT prompt, enabled FROM scheduled_tasks WHERE id = ?")
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
    let prompt: String = row.get("prompt");
    let enabled: i64 = row.get("enabled");
    assert_eq!(prompt, "проверь новости");
    assert_eq!(enabled, 1);
    assert_eq!(scheduled_task_count(&pool).await, 1);
}

/// # Panics
///
/// Panics when the list handler accepts a non-owner call.
#[tokio::test]
async fn list_scheduled_tasks_rejects_non_owner_dispatch() {
    let (_dir, pool) = test_pool().await;
    let url = Url::parse("http://127.0.0.1:1/v1").unwrap();
    let substituted = ToolRegistry::builtin().with(ToolSpec {
        name: "list_scheduled_tasks",
        description: "test-only",
        parameters: empty_parameters,
        visibility: ToolVisibility::All,
        kind: ToolKind::ListScheduledTasks,
    });
    let chat = ChatConfig::new(
        url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        url,
        SearchProvider::DuckDuckGo,
        None,
    )
    .with_tools(substituted);
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let ctx = tool_context(&chat, &pool, &stickers, &catalog, false);
    let mut state = ToolState::new(false, false);
    let call = json!({"function": {
        "name": "list_scheduled_tasks",
        "arguments": "{}",
    }});
    let output = run_tool_call(&call, &ctx, &mut state).await;
    assert_eq!(output, "инструмент доступен только владельцу бота");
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

/// Web search publishes its query and result-processing phases on one stub.
///
/// # Panics
///
/// Panics when the tool output, phase texts or message id differ.
#[tokio::test]
async fn web_search_publishes_search_and_processing_phases_on_one_stub() {
    let (_dir, pool) = test_pool().await;
    let llm_url = Url::parse("http://127.0.0.1:1/").unwrap();
    let body = json!({
        "success": true,
        "data": [{
            "title": "Rust",
            "url": "https://example.com/rust",
            "description": "language"
        }]
    })
    .to_string();
    let search = timed_mock_server(vec![(Duration::from_millis(1_300), body)]).await;
    let chat = ChatConfig::new(
        llm_url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        search.url.clone(),
        SearchProvider::Firecrawl,
        None,
    );
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let api = FeatureApi::new().await;
    let progress = TurnProgress::new(api.bot.clone(), ChatId(-920_031), MessageId(101), None);
    let mut ctx = tool_context(&chat, &pool, &stickers, &catalog, true);
    ctx.progress = Some(&progress);
    let mut state = ToolState::new(false, false);
    let call = json!({
        "function": {
            "name": "web_search",
            "arguments": "{\"query\":\"rust telegram\"}"
        }
    });
    let output = run_tool_call(&call, &ctx, &mut state).await;
    assert!(output.contains("example.com/rust"), "{output}");
    assert_eq!(state.search_calls, 1);
    let stub = progress.message_id().await.expect("stub message id");
    let requests = api.snapshot().await;
    let sends = requests
        .iter()
        .filter(|request| request.method == "sendmessage")
        .count();
    assert_eq!(sends, 1, "{requests:?}");
    let edits: Vec<_> = requests
        .iter()
        .filter(|request| request.method == "editmessagetext")
        .collect();
    let texts: Vec<&str> = edits
        .iter()
        .map(|request| request.fields["text"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(
        texts,
        [
            "🔎 Ищу: «rust telegram»",
            "📚 Обрабатываю результаты поиска"
        ]
    );
    for edit in edits {
        assert_eq!(edit.fields["message_id"], json!(stub.0));
    }
    search.task.abort();
}

/// Validation failures for long tools never create a progress stub.
///
/// # Panics
///
/// Panics when a validation failure touches Telegram.
#[tokio::test]
async fn validation_failures_do_not_create_a_progress_stub() {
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
    let api = FeatureApi::new().await;
    let progress = TurnProgress::new(api.bot.clone(), ChatId(-920_032), MessageId(102), None);
    let mut ctx = tool_context(&chat, &pool, &stickers, &catalog, true);
    ctx.progress = Some(&progress);
    let mut state = ToolState::new(false, false);
    let calls = [
        json!({"function": {"name": "web_search", "arguments": "{\"query\":\"   \"}"}}),
        json!({
            "function": {
                "name": "read_url",
                "arguments": "{\"url\":\"https://not-allowed.example/page?token=x\"}"
            }
        }),
        json!({"function": {"name": "inspect_code", "arguments": "{}"}}),
        json!({
            "function": {
                "name": "github_issue",
                "arguments": "{\"number\":0}"
            }
        }),
    ];
    for call in &calls {
        let output = run_tool_call(call, &ctx, &mut state).await;
        assert!(!output.is_empty(), "{output}");
    }
    assert_eq!(state.read_url_calls, 0);
    assert_eq!(state.github_calls, 0);
    assert_eq!(progress.message_id().await, None);
    assert!(api.snapshot().await.is_empty());
}

/// # Panics
///
/// Panics when selector routing, caps, or fail-closed behavior regress.
#[tokio::test]
async fn selector_chat_search_is_fail_closed_and_capped_once_per_reply() {
    let (_dir, pool) = test_pool().await;
    let url = Url::parse("http://127.0.0.1:1/v1").unwrap();
    let mut chat = ChatConfig::new(
        url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        url,
        SearchProvider::DuckDuckGo,
        None,
    );
    chat.chat_search_selector = true;
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let ctx = tool_context(&chat, &pool, &stickers, &catalog, false);
    let mut state = ToolState::new(false, false);
    let call = json!({"function": {"name": "chat_search", "arguments": "{\"query\":\"кот\"}"}});
    let first = run_tool_call(&call, &ctx, &mut state).await;
    assert_eq!(first, "chat_search: selector_not_configured");
    assert_eq!(state.chat_search_selector_calls, 1);
    assert_eq!(state.chat_search_calls, 1);
    assert!(state.discovered_urls.is_empty());
    let second = run_tool_call(&call, &ctx, &mut state).await;
    assert!(second.contains("лимит селекторного поиска"), "{second}");
    assert_eq!(state.chat_search_selector_calls, 1);
    assert_eq!(state.chat_search_calls, 1);

    let mut filtered_state = ToolState::new(false, false);
    let filtered = json!({
        "function": {
            "name": "chat_search",
            "arguments": "{\"query\":\"кот\",\"author_id\":2}"
        }
    });
    let output = run_tool_call(&filtered, &ctx, &mut filtered_state).await;
    assert_ne!(output, "chat_search: selector_not_configured");
    assert_eq!(filtered_state.chat_search_selector_calls, 0);
    assert_eq!(filtered_state.chat_search_calls, 1);
}

/// Malformed argument JSON must fail before dispatch instead of falling back to empty arguments.
const INVALID_ARGUMENT_ERROR: &str = "некорректные аргументы инструмента: нужен JSON-объект";

/// Covers missing, non-string and non-object payloads a model can emit.
fn malformed_tool_calls(name: &str) -> Vec<(&'static str, Value)> {
    vec![
        ("missing", json!({"function": {"name": name}})),
        (
            "null field",
            json!({"function": {"name": name, "arguments": null}}),
        ),
        (
            "object field",
            json!({"function": {"name": name, "arguments": {}}}),
        ),
        (
            "array field",
            json!({"function": {"name": name, "arguments": []}}),
        ),
        (
            "number field",
            json!({"function": {"name": name, "arguments": 42}}),
        ),
        (
            "bool field",
            json!({"function": {"name": name, "arguments": true}}),
        ),
        (
            "invalid json",
            json!({"function": {"name": name, "arguments": "{"}}),
        ),
        (
            "empty text",
            json!({"function": {"name": name, "arguments": ""}}),
        ),
        (
            "non-json text",
            json!({"function": {"name": name, "arguments": "not-json"}}),
        ),
        (
            "null text",
            json!({"function": {"name": name, "arguments": "null"}}),
        ),
        (
            "array text",
            json!({"function": {"name": name, "arguments": "[]"}}),
        ),
        (
            "number text",
            json!({"function": {"name": name, "arguments": "1"}}),
        ),
        (
            "string text",
            json!({"function": {"name": name, "arguments": "\"x\""}}),
        ),
        (
            "bool text",
            json!({"function": {"name": name, "arguments": "true"}}),
        ),
    ]
}

/// # Panics
///
/// Panics when a malformed argument shape reaches a handler or mutates state.
#[tokio::test]
async fn malformed_arguments_return_static_error_without_dispatch() {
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
    let catalog =
        StickerCatalog::for_tests(&[("sticker-file", "pack", "Pack", "🙂", "test sticker")]);
    let api = FeatureApi::new().await;
    let progress = TurnProgress::new(api.bot.clone(), ChatId(-920_032), MessageId(102), None);
    let mut ctx = tool_context(&chat, &pool, &stickers, &catalog, true);
    ctx.bot = Some(&api.bot);
    ctx.progress = Some(&progress);
    let job = chat
        .research_registry
        .start(ChatId(1), UserId(2), "вопрос", 1)
        .await
        .unwrap();

    for (case, call) in malformed_tool_calls("send_sticker") {
        let mut state = ToolState::new(false, false);
        let output = run_tool_call(&call, &ctx, &mut state).await;
        assert_eq!(output, INVALID_ARGUMENT_ERROR, "send_sticker {case}");
        assert_eq!(tool_outcome(&output), "error", "send_sticker {case}");
        assert!(state.sticker.is_none(), "send_sticker {case} set a sticker");
        assert!(!state.lookup_acked, "send_sticker {case} acked");
    }
    for (case, call) in malformed_tool_calls("read_logs") {
        let mut state = ToolState::new(false, false);
        let output = run_tool_call(&call, &ctx, &mut state).await;
        assert_eq!(output, INVALID_ARGUMENT_ERROR, "read_logs {case}");
        assert_eq!(state.read_logs_calls, 0, "read_logs {case}");
        assert!(!state.lookup_acked, "read_logs {case} acked");
    }
    for (case, call) in malformed_tool_calls("transcribe_image") {
        let mut state = ToolState::new(false, false);
        let output = run_tool_call(&call, &ctx, &mut state).await;
        assert_eq!(output, INVALID_ARGUMENT_ERROR, "transcribe_image {case}");
        assert_eq!(state.transcribe_calls, 0, "transcribe_image {case}");
        assert!(!state.lookup_acked, "transcribe_image {case} acked");
    }
    for (case, call) in malformed_tool_calls("research_cancel") {
        let mut state = ToolState::new(false, false);
        let output = run_tool_call(&call, &ctx, &mut state).await;
        assert_eq!(output, INVALID_ARGUMENT_ERROR, "research_cancel {case}");
        assert_eq!(state.research_cancel_calls, 0, "research_cancel {case}");
    }
    for (case, call) in malformed_tool_calls("web_search") {
        let mut state = ToolState::new(false, false);
        let output = run_tool_call(&call, &ctx, &mut state).await;
        assert_eq!(output, INVALID_ARGUMENT_ERROR, "web_search {case}");
        assert_eq!(state.search_calls, 0, "web_search {case}");
        assert!(!state.lookup_acked, "web_search {case} acked");
    }
    for name in ["update_scheduled_task", "delete_scheduled_task"] {
        for (case, call) in malformed_tool_calls(name) {
            let mut state = ToolState::new(false, false);
            let output = run_tool_call(&call, &ctx, &mut state).await;
            assert_eq!(output, INVALID_ARGUMENT_ERROR, "{name} {case}");
        }
    }
    assert_eq!(scheduled_task_count(&pool).await, 0);

    let (rows, _) = chat
        .research_registry
        .snapshots(SnapshotFilter {
            chat_id: ChatId(1),
            all_chats: false,
            owner: false,
            research_id: None,
        })
        .await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, job.id());
    assert_eq!(rows[0].status, ResearchStatus::Running);
    job.finish(ResearchStatus::Completed, 0, 0).await;
    assert!(progress.message_id().await.is_none());
    assert!(api.snapshot().await.is_empty());
}

/// # Panics
///
/// Panics when sticker selection reports delivery or overwrites the choice.
#[tokio::test]
async fn send_sticker_reports_pending_and_keeps_a_single_choice() {
    let (_dir, pool) = test_pool().await;
    let chat = ChatConfig::new(
        Url::parse("http://127.0.0.1:1/v1").unwrap(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        Url::parse("http://127.0.0.1:1/v1").unwrap(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let stickers = StickerReplies::for_tests();
    let catalog =
        StickerCatalog::for_tests(&[("sticker-file", "pack", "Pack", "🙂", "test sticker")]);
    let ctx = tool_context(&chat, &pool, &stickers, &catalog, true);
    let mut state = ToolState::new(false, false);
    let first = json!({
        "function": {
            "name": "send_sticker",
            "arguments": "{\"sticker_id\":\"pack:1\"}",
        }
    });
    let output = run_tool_call(&first, &ctx, &mut state).await;
    assert_eq!(output, "стикер будет отправлен вместе с ответом");
    assert_eq!(
        state.sticker.as_ref().map(|id| id.0.as_str()),
        Some("sticker-file")
    );

    let second = json!({
        "function": {
            "name": "send_sticker",
            "arguments": "{\"sticker_id\":\"pack:1\"}",
        }
    });
    let output = run_tool_call(&second, &ctx, &mut state).await;
    assert_eq!(output, "один стикер за ответ");
    assert_eq!(
        state.sticker.as_ref().map(|id| id.0.as_str()),
        Some("sticker-file")
    );

    let empty_catalog = StickerCatalog::for_tests(&[]);
    let empty_ctx = tool_context(&chat, &pool, &stickers, &empty_catalog, true);
    let mut empty_state = ToolState::new(false, false);
    let missing = json!({"function": {"name": "send_sticker", "arguments": "{}"}});
    let output = run_tool_call(&missing, &empty_ctx, &mut empty_state).await;
    assert_eq!(output, "нет подходящего стикера");
    assert!(empty_state.sticker.is_none());
}

/// # Panics
///
/// Panics when valid empty-object arguments do not reach zero-required tools.
#[tokio::test]
async fn valid_empty_object_reaches_zero_required_tools() {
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
    let catalog =
        StickerCatalog::for_tests(&[("sticker-file", "pack", "Pack", "🙂", "test sticker")]);
    let ctx = tool_context(&chat, &pool, &stickers, &catalog, true);
    let mut sticker_state = ToolState::new(false, false);
    let sticker = json!({"function": {"name": "send_sticker", "arguments": "{}"}});
    let sticker_output = run_tool_call(&sticker, &ctx, &mut sticker_state).await;
    assert_eq!(sticker_output, "стикер будет отправлен вместе с ответом");
    assert_eq!(
        sticker_state.sticker.as_ref().map(|id| id.0.as_str()),
        Some("sticker-file")
    );

    let logs = json!({"function": {"name": "read_logs", "arguments": "{}"}});
    let mut logs_state = ToolState::new(false, false);
    let logs_output = run_tool_call(&logs, &ctx, &mut logs_state).await;
    assert_ne!(logs_output, INVALID_ARGUMENT_ERROR);
    assert_eq!(logs_state.read_logs_calls, 1);

    let search = json!({"function": {"name": "web_search", "arguments": "{}"}});
    let mut search_state = ToolState::new(false, false);
    let search_output = run_tool_call(&search, &ctx, &mut search_state).await;
    assert_eq!(search_output, "Инструмент недоступен.");
    assert_eq!(search_state.search_calls, 0);
}

/// # Panics
///
/// Panics when authorization checks stop preceding argument validation.
#[tokio::test]
async fn malformed_arguments_preserve_gating_precedence() {
    let (_dir, pool) = test_pool().await;
    let url = Url::parse("http://127.0.0.1:1/v1").unwrap();
    let chat = ChatConfig::new(
        url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let ctx = tool_context(&chat, &pool, &stickers, &catalog, true);
    let mut unknown_state = ToolState::new(false, false);
    let unknown = json!({"function": {"name": "no_such_tool", "arguments": "[]"}});
    assert_eq!(
        run_tool_call(&unknown, &ctx, &mut unknown_state).await,
        "Инструмент недоступен."
    );

    let non_owner = tool_context(&chat, &pool, &stickers, &catalog, false);
    let hidden = json!({"function": {"name": "read_logs", "arguments": "[]"}});
    let mut hidden_state = ToolState::new(false, false);
    assert_eq!(
        run_tool_call(&hidden, &non_owner, &mut hidden_state).await,
        "Инструмент недоступен."
    );
    assert_eq!(hidden_state.read_logs_calls, 0);

    let substituted = ToolRegistry::builtin().with(ToolSpec {
        name: "read_logs",
        description: "test-only",
        parameters: empty_parameters,
        visibility: ToolVisibility::All,
        kind: ToolKind::ReadLogs,
    });
    let non_owner_chat = ChatConfig::new(
        url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        url,
        SearchProvider::DuckDuckGo,
        None,
    )
    .with_tools(substituted);
    let substituted_ctx = tool_context(&non_owner_chat, &pool, &stickers, &catalog, false);
    let mut substituted_state = ToolState::new(false, false);
    assert_eq!(
        run_tool_call(&hidden, &substituted_ctx, &mut substituted_state).await,
        INVALID_ARGUMENT_ERROR
    );
    assert_eq!(substituted_state.read_logs_calls, 0);

    let mut denied_state = ToolState::new(false, false);
    denied_state.research.used = true;
    let denied = json!({"function": {"name": "send_sticker", "arguments": "[]"}});
    assert_eq!(
        run_tool_call(&denied, &ctx, &mut denied_state).await,
        "в режиме ресерча инструмент недоступен"
    );
    assert!(denied_state.sticker.is_none());
}
