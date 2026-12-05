use crate::test_support::*;
use crate::*;
use serde_json::json;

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
        read_url_targets: &[],
    };
    let mut state = ToolState::new(false, false);
    let call = json!({"function": {"name": "read_logs", "arguments": "{}"}});
    let output = run_tool_call(&call, &ctx, &mut state).await;
    assert_eq!(output, "read_logs доступен только владельцу бота");
    assert_eq!(state.read_logs_calls, 0);
}

/// # Panics
///
/// Panics when a parse expectation differs.
#[test]
fn transcribe_message_id_accepts_numbers_and_numeric_strings() {
    assert_eq!(chat_tools::transcribe_message_id(&json!({})), Ok(None));
    assert_eq!(
        chat_tools::transcribe_message_id(&json!({"message_id": null})),
        Ok(None)
    );
    assert_eq!(
        chat_tools::transcribe_message_id(&json!({"message_id": 42_i64})),
        Ok(Some(42_i64))
    );
    assert_eq!(
        chat_tools::transcribe_message_id(&json!({"message_id": " 42 "})),
        Ok(Some(42_i64))
    );
    for bad in [
        json!({"message_id": 0_i64}),
        json!({"message_id": -1_i64}),
        json!({"message_id": "abc"}),
        json!({"message_id": 1.5_f64}),
        json!({"message_id": true}),
    ] {
        assert!(
            chat_tools::transcribe_message_id(&bad).is_err(),
            "{bad} must be rejected"
        );
    }
}
