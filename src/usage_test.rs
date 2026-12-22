use crate::test_support::*;
use crate::*;
use serde_json::json;

fn tokens(input: i64, output: i64, cached: i64, reasoning: i64) -> Usage {
    Usage {
        input_tokens: input,
        output_tokens: output,
        cached_tokens: cached,
        reasoning_tokens: reasoning,
    }
}

fn site(chat_id: i64, user_id: u64, name: &str) -> UsageSite {
    UsageSite {
        chat_id: ChatId(chat_id),
        user_id: UserId(user_id),
        author_name: name.to_owned(),
    }
}

/// Builds the tool-call payload from the canned provider response.
///
/// # Panics
///
/// Panics when the canned response is not valid JSON or has no tool call.
fn tool_call(name: &str, arguments: Value) -> Value {
    serde_json::from_str::<Value>(&tool_response(name, arguments))
        .unwrap()
        .pointer("/choices/0/message/tool_calls/0")
        .cloned()
        .unwrap()
}

/// Parses the provider usage shapes into normalized counters.
///
/// # Panics
///
/// Panics when an expected usage value differs.
#[test]
fn parses_provider_usage_shapes() {
    let openai = json!({"usage": {
        "prompt_tokens": 1200_i32,
        "completion_tokens": 300_i32,
        "total_tokens": 1500_i32,
        "prompt_tokens_details": {"cached_tokens": 200_i32},
        "completion_tokens_details": {"reasoning_tokens": 50_i32},
    }});
    assert_eq!(
        Usage::from_response(&openai),
        Some(tokens(1200, 300, 200, 50))
    );

    let alternate = json!({"usage": {"input_tokens": 10_i32, "output_tokens": 5_i32}});
    assert_eq!(Usage::from_response(&alternate), Some(tokens(10, 5, 0, 0)));

    let total_only = json!({"usage": {"total_tokens": 42_i32}});
    assert_eq!(Usage::from_response(&total_only), Some(tokens(42, 0, 0, 0)));

    let split_fallback = json!({"usage": {"completion_tokens": 4_i32, "total_tokens": 10_i32}});
    assert_eq!(
        Usage::from_response(&split_fallback),
        Some(tokens(6, 4, 0, 0))
    );

    assert_eq!(Usage::from_response(&json!({"choices": []})), None);
    assert_eq!(Usage::from_response(&json!({"usage": {}})), None);
}

/// Bills cached input tokens at the cached price.
///
/// # Panics
///
/// Panics when a cost calculation differs.
#[test]
fn bills_cached_input_at_its_own_price() {
    // Defaults: $0.27/M input, $0.07/M cached input, $1.10/M output.
    assert_eq!(tokens(1000, 500, 200, 50).cost_microdollars(), 780);
    assert_eq!(tokens(1000, 0, 0, 0).cost_microdollars(), 270);
    assert_eq!(tokens(0, 1000, 0, 0).cost_microdollars(), 1100);
    // Cached tokens cannot exceed input; only input price applies to the rest.
    assert_eq!(tokens(100, 0, 500, 0).cost_microdollars(), 7);
    assert_eq!(tokens(0, 0, 0, 0).cost_microdollars(), 0);
}

/// Formats microdollars as a USD string.
///
/// # Panics
///
/// Panics when the formatted value differs.
#[test]
fn formats_cost_as_usd() {
    assert_eq!(format_cost(780), "$0.0008");
    assert_eq!(format_cost(12_300), "$0.0123");
    assert_eq!(format_cost(0), "$0.0000");
    assert_eq!(format_cost(-5), "$0.0000");
}

/// Rejects usage-related configuration values outside their bounds.
///
/// # Panics
///
/// Panics when an invalid value is accepted or the error text differs.
#[test]
fn usage_config_bounds_are_validated() {
    let mut cfg = Config::default();
    cfg.usage.retention_days = 0;
    assert!(cfg.validate().unwrap_err().contains("usage.retention_days"));

    let mut long_retention_cfg = Config::default();
    long_retention_cfg.usage.retention_days = 3651;
    assert!(
        long_retention_cfg
            .validate()
            .unwrap_err()
            .contains("usage.retention_days")
    );

    let mut input_price_cfg = Config::default();
    input_price_cfg.usage.input_price_per_m = -0.1_f64;
    assert!(
        input_price_cfg
            .validate()
            .unwrap_err()
            .contains("usage.input_price_per_m")
    );

    let mut cached_price_cfg = Config::default();
    cached_price_cfg.usage.cached_input_price_per_m = f64::INFINITY;
    assert!(
        cached_price_cfg
            .validate()
            .unwrap_err()
            .contains("usage.cached_input_price_per_m")
    );

    let mut output_price_cfg = Config::default();
    output_price_cfg.usage.output_price_per_m = f64::NAN;
    assert!(
        output_price_cfg
            .validate()
            .unwrap_err()
            .contains("usage.output_price_per_m")
    );

    let mut calls_cfg = Config::default();
    calls_cfg.chat.usage_stats_calls_per_reply = 0;
    assert!(
        calls_cfg
            .validate()
            .unwrap_err()
            .contains("chat.usage_stats_calls_per_reply")
    );
}

/// Returns the provider usage on a successful completion.
///
/// # Panics
///
/// Panics when the request fails or the usage differs.
#[tokio::test]
async fn completion_returns_provider_usage() {
    let server = mock_server(vec![
        json!({
            "choices": [{"message": {"role": "assistant", "content": "ok"}}],
            "usage": {"prompt_tokens": 10_i32, "completion_tokens": 3_i32, "total_tokens": 13_i32},
        })
        .to_string(),
    ])
    .await;
    let chat = ChatConfig::new(
        server.url.clone(),
        "key".to_owned(),
        "test-model".to_owned(),
        server.url.clone(),
        SearchProvider::Auto,
        None,
    );
    let messages = [json!({"role": "user", "content": "hi"})];
    let completion = chat
        .complete(&CompletionRequest::new(&messages, false, 100))
        .await
        .unwrap();
    assert_eq!(completion.usage, Some(tokens(10, 3, 0, 0)));
    assert_eq!(completion.message["content"], "ok");
}

/// Records per-user spend and reports it for one chat.
///
/// # Panics
///
/// Panics when recording or reporting fails, or a total differs.
#[tokio::test]
async fn records_and_reports_spend_for_one_chat() {
    let (_dir, pool) = test_pool().await;
    let chat = ChatId(-100);
    site(-100, 7, "Алиса")
        .record(&pool, "test-model", KIND_CHAT, Some(tokens(1000, 0, 0, 0)))
        .await;
    site(-100, 8, "Боб")
        .record(&pool, "test-model", KIND_CHAT, Some(tokens(0, 1000, 0, 0)))
        .await;
    site(-100, 9, "Без usage")
        .record(&pool, "test-model", KIND_CHAT, None)
        .await;

    let summary = report(
        &pool,
        UsageQuery {
            chat_id: chat.0,
            days: 7,
            user_id: None,
            all_chats: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(summary["totals"]["requests"], 2_i32);
    assert_eq!(summary["totals"]["input_tokens"], 1000_i32);
    assert_eq!(summary["totals"]["output_tokens"], 1000_i32);
    assert_eq!(summary["totals"]["cost_usd"], "$0.0014");
    assert_eq!(summary["truncated"], false);
    assert_eq!(summary["users"][0]["user_id"], 8_i32);
    assert_eq!(summary["users"][0]["cost_usd"], "$0.0011");
    assert_eq!(summary["users"][1]["user_id"], 7_i32);
    assert_eq!(summary["users"][1]["cost_usd"], "$0.0003");

    let filtered = report(
        &pool,
        UsageQuery {
            chat_id: chat.0,
            days: 7,
            user_id: Some(7),
            all_chats: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(filtered["totals"]["requests"], 1_i32);
    assert_eq!(filtered["users"].as_array().unwrap().len(), 1);
    assert_eq!(filtered["users"][0]["user_id"], 7_i32);
}

/// Scopes reports per chat and prunes rows past retention.
///
/// # Panics
///
/// Panics when recording, reporting or pruning fails, or a total differs.
#[tokio::test]
async fn scopes_chat_reports_and_prunes_retention() {
    let (_dir, pool) = test_pool().await;
    site(-1, 7, "Алиса")
        .record(&pool, "test-model", KIND_CHAT, Some(tokens(100, 0, 0, 0)))
        .await;
    site(-2, 7, "Алиса")
        .record(&pool, "test-model", KIND_CHAT, Some(tokens(0, 10, 0, 0)))
        .await;

    let one_chat = report(
        &pool,
        UsageQuery {
            chat_id: -1,
            days: 7,
            user_id: None,
            all_chats: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(one_chat["totals"]["requests"], 1_i32);
    assert_eq!(one_chat["totals"]["input_tokens"], 100_i32);
    assert!(one_chat.get("chats").is_none());

    let all_chats = report(
        &pool,
        UsageQuery {
            chat_id: -1,
            days: 7,
            user_id: None,
            all_chats: true,
        },
    )
    .await
    .unwrap();
    assert_eq!(all_chats["totals"]["requests"], 2_i32);
    assert_eq!(all_chats["chats"].as_array().unwrap().len(), 2);

    if let Err(error) = sqlx::query(
        "INSERT INTO llm_usage (chat_id, user_id, author_name, model, kind, input_tokens, output_tokens, cached_tokens, reasoning_tokens, cost_microdollars, created_at) \
         VALUES (?, ?, ?, ?, ?, 1, 0, 0, 0, 0, ?)",
    )
    .bind(-1_i64)
    .bind(7_i64)
    .bind("Алиса")
    .bind("test-model")
    .bind(KIND_CHAT)
    .bind(unix_now() - 91 * 86_400)
    .execute(&pool)
    .await
    {
        panic!("insert failed: {error}");
    }

    // A wider request cannot see rows that retention already discards.
    let retained = report(
        &pool,
        UsageQuery {
            chat_id: -1,
            days: 365,
            user_id: None,
            all_chats: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(retained["days"], 90_i32);
    assert_eq!(retained["totals"]["requests"], 1_i32);
    assert_eq!(retained["totals"]["input_tokens"], 100_i32);

    let pruned = prune(&pool, unix_now()).await.unwrap();
    assert_eq!(pruned, 1);
}

/// Caps grouped rows while keeping full totals.
///
/// # Panics
///
/// Panics when recording or reporting fails, or a total differs.
#[tokio::test]
async fn caps_grouped_rows_but_keeps_full_totals() {
    let (_dir, pool) = test_pool().await;
    for user_id in 1..=20 {
        site(-1, user_id, "участник")
            .record(&pool, "test-model", KIND_CHAT, Some(tokens(10, 0, 0, 0)))
            .await;
    }
    let query = UsageQuery {
        chat_id: -1,
        days: 7,
        user_id: None,
        all_chats: false,
    };
    let exact = report(&pool, query).await.unwrap();
    assert_eq!(exact["users"].as_array().unwrap().len(), 20);
    assert_eq!(exact["truncated"], false);

    site(-1, 21, "участник")
        .record(&pool, "test-model", KIND_CHAT, Some(tokens(10, 0, 0, 0)))
        .await;
    let capped = report(
        &pool,
        UsageQuery {
            chat_id: -1,
            days: 7,
            user_id: None,
            all_chats: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(capped["users"].as_array().unwrap().len(), 20);
    assert_eq!(capped["totals"]["requests"], 21_i32);
    assert_eq!(capped["totals"]["input_tokens"], 210_i32);
    assert_eq!(capped["truncated"], true);
}

/// The usage tool keeps other chats private and honors the per-reply budget.
///
/// # Panics
///
/// Panics when the pool, client or tool call setup fails, or a result differs.
#[tokio::test]
async fn usage_tool_keeps_other_chats_private_and_honors_budget() {
    let (_dir, pool) = test_pool().await;
    site(-1, 7, "Алиса")
        .record(&pool, "test-model", KIND_CHAT, Some(tokens(100, 0, 0, 0)))
        .await;
    site(-2, 8, "Боб")
        .record(&pool, "test-model", KIND_CHAT, Some(tokens(0, 100, 0, 0)))
        .await;

    let chat = ChatConfig::new(
        Url::parse("http://127.0.0.1:1/v1").unwrap(),
        "key".to_owned(),
        "test-model".to_owned(),
        Url::parse("http://127.0.0.1:1/").unwrap(),
        SearchProvider::Auto,
        None,
    );
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let call = tool_call("usage_stats", json!({"all_chats": true}));
    let ctx = ToolContext {
        scheduled_run: false,
        chat: &chat,
        pool: &pool,
        stickers: &stickers,
        catalog: &catalog,
        proposal: None,
        owner: false,
        chat_id: ChatId(-1),
        user_id: UserId(7),
        reply_user_id: None,
        sender_name: "Алиса",
        username: None,
        message_id: 1,
        bot: None,
        progress: None,
        read_url_targets: &[],
        replay_ids: &[],
    };

    let mut member_state = ToolState::new(false, false);
    let member: Value =
        serde_json::from_str(&run_tool_call(&call, &ctx, &mut member_state).await).unwrap();
    assert_eq!(member["chat_id"], -1_i32);
    assert_eq!(member["totals"]["requests"], 1_i32);
    assert!(member.get("chats").is_none());

    let owner_ctx = ToolContext { owner: true, ..ctx };
    let mut owner_state = ToolState::new(false, false);
    let owner: Value =
        serde_json::from_str(&run_tool_call(&call, &owner_ctx, &mut owner_state).await).unwrap();
    assert_eq!(owner["totals"]["requests"], 2_i32);
    assert_eq!(owner["chats"].as_array().unwrap().len(), 2);

    let mut budget_state = ToolState::new(false, false);
    let mut last = String::new();
    for _ in 0..=config().chat.usage_stats_calls_per_reply {
        last = run_tool_call(&call, &owner_ctx, &mut budget_state).await;
    }
    assert!(last.contains("лимит"), "{last}");
}
